//! What `kr doctor` says of this computer's listing.
//!
//! The check reports the last result the service confirmed, and what the host itself knows: that it
//! is not signed in, that the service offers no list, or that a sign-out is not settled, in which
//! case the computer may still be on the list. It never says a computer is listed because a
//! request was sent, and it says nothing of a result that belongs to
//! another sign-in than the one this computer holds now: after a new sign-in, and before its first
//! answer, there is no result to report. A listing does not admit a device here. This check is
//! about the account's list, not about who may reach the computer.

use kr_client::services::machines::MAX_MACHINES;
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};

use super::record::{Confirmed, Row};
use super::{Answer, Observed};
use crate::relay_leases::STANDING_RETRY;

/// The identifier the check is published under.
const ID: &str = "machine-listing";

/// What the check examines: what the service last answered, and not what the account's list holds.
const TITLE: &str = "Your account's list: the service's last answer";

/// A day, in milliseconds.
const DAY_MS: u64 = 86_400_000;

/// A host with no account service to sign in at, or whose route to it is closed.
const NO_SERVICE: &str = "This computer reaches no account service, so it does not list itself.";

/// A host that holds no sign-in.
const NOT_SIGNED_IN: &str = "This computer is not signed in, so it does not list itself.";

/// A host whose store of the sign-in could not be read, so that the check cannot judge either way.
const UNREAD: &str = "This computer's sign-in could not be read.";

/// Said, in place of [`NOT_SIGNED_IN`], only while a row of the record remains and the keeper's last
/// look, which was made while no sign-in stood, read an ending that the host still owes the
/// service. It speaks from the last look that ended, which is at most one pace old unless a look or
/// a try that is under way holds the next one back. It says "a sign-out" because an older ending
/// can be the one that is owed, and "settled" because the service may have taken the ending where
/// this computer could not record that. Each look sends the ending again, so it says so, with the
/// pace of the look.
fn ending_not_settled() -> Sentence {
    Sentence::new()
        .stated(
            "A sign-out is not settled with the service yet. Until then this computer can stay \
             on your account's list. It tries again every ",
        )
        .number(STANDING_RETRY.as_secs() / 60)
        .stated(" minutes.")
}

/// A service whose offered list does not name the scope that lists computers.
const NOT_OFFERED: &str = "The account service does not offer a list of computers, so this \
                           computer does not list itself.";

/// A sign-in that has no answer from the service yet, or only an older sign-in's.
const NO_ANSWER: &str = "This computer has no answer from the service about its listing yet.";

/// The person removed this computer from the account's list.
const REMOVED: &str = "Not listed: an app removed this computer from your account's list. Sign in \
                       again at this computer to list it.";

/// The last request failed, or was cut, and its write may or may not stand.
const NOT_CONFIRMED: &str =
    "Not confirmed: the last request to the service failed. It tries again.";

/// The service asks for a new sign-in: it confirmed that, and not whether the computer is listed.
const SIGN_IN_REFUSED: &str =
    "Not confirmed: the service asks for a new sign-in. Sign in again at this computer.";

/// The sign-in was not given the scope that lists this computer.
const NO_SCOPE: &str = "Not listed: the sign-in does not list this computer. Sign in again.";

/// The check for this computer's listing, from the sign-in the host holds now (none when it is
/// signed out), what the keeper has seen in this run, the record's row of that sign-in, whether
/// the host owes the service an ending while a row of the record remains (true only for a look
/// that was made while no sign-in stood and could read what is held), and the time.
///
/// What the keeper saw counts only where it is of the sign-in held now. Otherwise the row of that
/// sign-in speaks, which is how a restart is read. A row of another sign-in is never passed in.
#[must_use]
pub fn check(
    present: Option<&str>,
    observed: &Observed,
    row: Option<&Row>,
    ending_waits: bool,
    now_ms: u64,
) -> DoctorCheck {
    let Some(present) = present else {
        return if ending_waits {
            warning(ending_not_settled())
        } else {
            not_applicable(NOT_SIGNED_IN)
        };
    };
    let answer = if observed.sign_in.as_deref() == Some(present) {
        observed.last
    } else {
        None
    };
    match answer {
        Some(Answer::Listed) => listed(row, now_ms),
        Some(Answer::Removed) => warning(Sentence::new().stated(REMOVED)),
        Some(Answer::Full) => full(),
        // A request that failed is a failure only after the service has answered the sign-in: the
        // record keeps what it last said. With no answer at all it is no answer.
        Some(Answer::Failed) => {
            if observed.answered || row.is_some_and(|row| row.last_result.is_some()) {
                warning(Sentence::new().stated(NOT_CONFIRMED))
            } else {
                not_applicable(NO_ANSWER)
            }
        }
        Some(Answer::SignInRefused) => warning(Sentence::new().stated(SIGN_IN_REFUSED)),
        Some(Answer::NoScope) => warning(Sentence::new().stated(NO_SCOPE)),
        Some(Answer::NotOffered) => not_applicable(NOT_OFFERED),
        // A try that was cancelled, or that the configuration refused, has no result, and none
        // was seen yet: the record speaks.
        Some(Answer::Cancelled | Answer::NotConfigured) | None => from_record(row, now_ms),
    }
}

/// The check for a host that has no keeper: its document names no managed service, or its route is
/// closed.
#[must_use]
pub fn unconfigured_check() -> DoctorCheck {
    not_applicable(NO_SERVICE)
}

/// The check for a host whose sign-in could not be read: it judges nothing, and says so.
#[must_use]
pub fn unread_check() -> DoctorCheck {
    not_applicable(UNREAD)
}

/// What the record says of the sign-in held now, for a run that has no answer of its own yet.
fn from_record(row: Option<&Row>, now_ms: u64) -> DoctorCheck {
    match row.and_then(|row| row.last_result) {
        Some(Confirmed::Listed) => listed(row, now_ms),
        Some(Confirmed::Removed) => warning(Sentence::new().stated(REMOVED)),
        Some(Confirmed::Full) => full(),
        Some(Confirmed::SignInRefused) => warning(Sentence::new().stated(SIGN_IN_REFUSED)),
        None => not_applicable(NO_ANSWER),
    }
}

/// The computer is listed, and the service accepted the listing this long ago.
fn listed(row: Option<&Row>, now_ms: u64) -> DoctorCheck {
    let sentence = Sentence::new().stated("Listed in your account.");
    let Some(accepted) = row.and_then(|row| row.last_accepted_ms) else {
        return DoctorCheck::new(ID, TITLE, DoctorStatus::Ok, sentence, None);
    };
    let sentence = sentence.stated(" The service last accepted this computer's listing ");
    let sentence = match now_ms.saturating_sub(accepted) / DAY_MS {
        0 => sentence.stated("today."),
        1 => sentence.stated("1 day ago."),
        days => sentence.number(days).stated(" days ago."),
    };
    DoctorCheck::new(ID, TITLE, DoctorStatus::Ok, sentence, None)
}

/// The account lists as many computers as it keeps.
fn full() -> DoctorCheck {
    warning(
        Sentence::new()
            .stated("Not listed: your account lists ")
            .number(MAX_MACHINES as u64)
            .stated(" computers. Remove one in an app; this computer tries again every ")
            .number(STANDING_RETRY.as_secs() / 60)
            .stated(" minutes."),
    )
}

fn warning(detail: Sentence) -> DoctorCheck {
    DoctorCheck::new(ID, TITLE, DoctorStatus::Warning, detail, None)
}

fn not_applicable(detail: &'static str) -> DoctorCheck {
    DoctorCheck::new(
        ID,
        TITLE,
        DoctorStatus::NotApplicable,
        Sentence::new().stated(detail),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_790_000_000_000;

    /// The check of a host that has no row waiting for an ending to be told.
    fn check(
        present: Option<&str>,
        observed: &Observed,
        row: Option<&Row>,
        now_ms: u64,
    ) -> DoctorCheck {
        super::check(present, observed, row, false, now_ms)
    }

    fn row(last_result: Option<Confirmed>, accepted_ago_ms: Option<u64>) -> Row {
        Row {
            sign_in: "now".to_owned(),
            service: "https://account.example".to_owned(),
            first_sent_ms: NOW - 5 * DAY_MS,
            last_sent_ms: NOW - 1,
            last_result,
            last_accepted_ms: accepted_ago_ms.map(|ago| NOW - ago),
        }
    }

    fn seen(sign_in: &str, last: Answer) -> Observed {
        Observed {
            sign_in: Some(sign_in.to_owned()),
            last: Some(last),
            answered: last.is_the_services(),
        }
    }

    /// What the keeper has seen after the service answered once and a later request failed.
    fn failed_after_an_answer(sign_in: &str) -> Observed {
        Observed {
            answered: true,
            ..seen(sign_in, Answer::Failed)
        }
    }

    fn says(check: &DoctorCheck, status: DoctorStatus, words: &str) {
        assert_eq!(check.id(), "machine-listing");
        assert_eq!(
            check.title(),
            "Your account's list: the service's last answer"
        );
        assert_eq!(check.status, status);
        assert_eq!(check.detail(), words);
        assert_eq!(check.remedy(), None);
    }

    #[test]
    fn a_listing_the_service_accepted_today_says_today() {
        let row = row(Some(Confirmed::Listed), Some(0));
        let check = check(Some("now"), &seen("now", Answer::Listed), Some(&row), NOW);
        says(
            &check,
            DoctorStatus::Ok,
            "Listed in your account. The service last accepted this computer's listing today.",
        );
    }

    #[test]
    fn a_listing_is_dated_in_whole_days() {
        let one = row(Some(Confirmed::Listed), Some(DAY_MS));
        let almost_two = row(Some(Confirmed::Listed), Some(2 * DAY_MS - 1));
        let three = row(Some(Confirmed::Listed), Some(3 * DAY_MS + 5));
        let in_day = row(Some(Confirmed::Listed), Some(DAY_MS - 1));
        for (row, words) in [
            (
                in_day,
                "Listed in your account. The service last accepted this computer's listing today.",
            ),
            (
                one,
                "Listed in your account. The service last accepted this computer's listing 1 day \
                 ago.",
            ),
            (
                almost_two,
                "Listed in your account. The service last accepted this computer's listing 1 day \
                 ago.",
            ),
            (
                three,
                "Listed in your account. The service last accepted this computer's listing 3 \
                 days ago.",
            ),
        ] {
            let check = check(Some("now"), &seen("now", Answer::Listed), Some(&row), NOW);
            says(&check, DoctorStatus::Ok, words);
        }
    }

    #[test]
    fn a_clock_that_moved_back_dates_a_listing_today() {
        let row = Row {
            last_accepted_ms: Some(NOW + DAY_MS),
            ..row(Some(Confirmed::Listed), None)
        };
        let check = check(Some("now"), &seen("now", Answer::Listed), Some(&row), NOW);
        says(
            &check,
            DoctorStatus::Ok,
            "Listed in your account. The service last accepted this computer's listing today.",
        );
    }

    #[test]
    fn a_listing_whose_time_the_record_lacks_says_only_that_it_is_listed() {
        let row = row(Some(Confirmed::Listed), None);
        let check = check(Some("now"), &seen("now", Answer::Listed), Some(&row), NOW);
        says(&check, DoctorStatus::Ok, "Listed in your account.");
    }

    #[test]
    fn a_removed_listing_says_an_app_removed_it_and_how_to_come_back() {
        let check = check(Some("now"), &seen("now", Answer::Removed), None, NOW);
        says(
            &check,
            DoctorStatus::Warning,
            "Not listed: an app removed this computer from your account's list. Sign in again at \
             this computer to list it.",
        );
    }

    #[test]
    fn a_full_account_says_how_many_it_lists_and_when_this_computer_tries_again() {
        let check = check(Some("now"), &seen("now", Answer::Full), None, NOW);
        says(
            &check,
            DoctorStatus::Warning,
            "Not listed: your account lists 32 computers. Remove one in an app; this computer \
             tries again every 5 minutes.",
        );
    }

    #[test]
    fn a_failed_request_with_no_answer_of_the_service_is_no_answer() {
        let check = check(Some("now"), &seen("now", Answer::Failed), None, NOW);
        says(
            &check,
            DoctorStatus::NotApplicable,
            "This computer has no answer from the service about its listing yet.",
        );
        // A row that holds no result of the service does not make a failure of it either.
        let sent = row(None, None);
        let check = check_with_row(&sent);
        assert_eq!(check.status, DoctorStatus::NotApplicable);
    }

    fn check_with_row(row: &Row) -> DoctorCheck {
        check(Some("now"), &seen("now", Answer::Failed), Some(row), NOW)
    }

    #[test]
    fn a_failed_request_after_an_answer_of_the_service_is_not_confirmed() {
        let words = "Not confirmed: the last request to the service failed. It tries again.";
        // The answer was seen in this run.
        let check = check(Some("now"), &failed_after_an_answer("now"), None, NOW);
        says(&check, DoctorStatus::Warning, words);
        // The answer is the one the record holds, as after a restart.
        let listed = row(Some(Confirmed::Listed), Some(0));
        says(&check_with_row(&listed), DoctorStatus::Warning, words);
    }

    #[test]
    fn a_service_that_asks_for_a_new_sign_in_is_reported_as_that_and_never_as_trying_again() {
        let check = check(Some("now"), &seen("now", Answer::SignInRefused), None, NOW);
        says(
            &check,
            DoctorStatus::Warning,
            "Not confirmed: the service asks for a new sign-in. Sign in again at this computer.",
        );
        assert!(!check.detail().contains("tries again"));
    }

    #[test]
    fn a_sign_in_without_the_scope_says_to_sign_in_again() {
        let check = check(Some("now"), &seen("now", Answer::NoScope), None, NOW);
        says(
            &check,
            DoctorStatus::Warning,
            "Not listed: the sign-in does not list this computer. Sign in again.",
        );
    }

    #[test]
    fn a_service_that_lists_no_computers_is_not_applicable() {
        let check = check(Some("now"), &seen("now", Answer::NotOffered), None, NOW);
        says(
            &check,
            DoctorStatus::NotApplicable,
            "The account service does not offer a list of computers, so this computer does not \
             list itself.",
        );
    }

    #[test]
    fn a_host_with_no_sign_in_is_not_applicable() {
        let check = check(None, &seen("earlier", Answer::Listed), None, NOW);
        says(
            &check,
            DoctorStatus::NotApplicable,
            "This computer is not signed in, so it does not list itself.",
        );
    }

    #[test]
    fn a_host_with_no_sign_in_that_owes_an_ending_says_a_sign_out_is_not_settled() {
        let check = super::check(None, &seen("earlier", Answer::Listed), None, true, NOW);
        says(
            &check,
            DoctorStatus::NotApplicable,
            "This computer is not signed in, so it does not list itself. A sign-out is not \
             settled with the service yet. Until then this computer can stay on your account's \
             list.",
        );
    }

    #[test]
    fn a_host_whose_sign_in_could_not_be_read_says_so_and_judges_nothing() {
        says(
            &unread_check(),
            DoctorStatus::NotApplicable,
            "This computer's sign-in could not be read.",
        );
    }

    #[test]
    fn a_host_with_no_keeper_is_not_applicable() {
        says(
            &unconfigured_check(),
            DoctorStatus::NotApplicable,
            "This computer reaches no account service, so it does not list itself.",
        );
    }

    #[test]
    fn before_the_first_answer_the_check_is_not_applicable_and_never_a_warning() {
        let none = check(Some("now"), &Observed::default(), None, NOW);
        says(
            &none,
            DoctorStatus::NotApplicable,
            "This computer has no answer from the service about its listing yet.",
        );
        // A request that has been sent and not answered leaves a row with no result.
        let sent = row(None, None);
        let unanswered = check(Some("now"), &Observed::default(), Some(&sent), NOW);
        assert_eq!(unanswered.status, DoctorStatus::NotApplicable);
    }

    #[test]
    fn an_answer_of_an_earlier_sign_in_is_no_result_of_this_one() {
        for last in [
            Answer::Listed,
            Answer::Removed,
            Answer::Full,
            Answer::Failed,
            Answer::SignInRefused,
            Answer::NoScope,
            Answer::NotOffered,
        ] {
            let check = check(Some("now"), &seen("earlier", last), None, NOW);
            assert_eq!(
                check.status,
                DoctorStatus::NotApplicable,
                "an answer of another sign-in is not reported: {last:?}"
            );
            assert_eq!(
                check.detail(),
                "This computer has no answer from the service about its listing yet."
            );
        }
    }

    #[test]
    fn a_restart_reports_what_the_record_holds_of_the_sign_in() {
        let listed = row(Some(Confirmed::Listed), Some(2 * DAY_MS));
        let check_listed = check(Some("now"), &Observed::default(), Some(&listed), NOW);
        says(
            &check_listed,
            DoctorStatus::Ok,
            "Listed in your account. The service last accepted this computer's listing 2 days \
             ago.",
        );
        let removed = row(Some(Confirmed::Removed), None);
        assert_eq!(
            check(Some("now"), &Observed::default(), Some(&removed), NOW).detail(),
            "Not listed: an app removed this computer from your account's list. Sign in again at \
             this computer to list it."
        );
        let full = row(Some(Confirmed::Full), None);
        assert_eq!(
            check(Some("now"), &Observed::default(), Some(&full), NOW).status,
            DoctorStatus::Warning
        );
    }

    #[test]
    fn a_try_with_no_result_leaves_the_record_to_speak() {
        let listed = row(Some(Confirmed::Listed), Some(0));
        for last in [Answer::Cancelled, Answer::NotConfigured] {
            let check = check(Some("now"), &seen("now", last), Some(&listed), NOW);
            assert_eq!(check.status, DoctorStatus::Ok, "{last:?}");
        }
    }

    #[test]
    fn the_words_carry_no_name_key_or_address_of_this_computer() {
        // Every sentence is a literal of this source or a number; none can hold the sign-in's name,
        // which has the form of sixteen hexadecimal digits.
        const NAME: &str = "3fa9c07d51be2a64";
        let row = row(Some(Confirmed::Listed), Some(0));
        for last in [
            Answer::Listed,
            Answer::Removed,
            Answer::Full,
            Answer::Failed,
            Answer::SignInRefused,
            Answer::NoScope,
            Answer::NotOffered,
        ] {
            let check = check(Some(NAME), &seen(NAME, last), Some(&row), NOW);
            assert!(!check.detail().contains(NAME), "{last:?}");
            assert!(!check.detail().contains("account.example"), "{last:?}");
        }
    }
}
