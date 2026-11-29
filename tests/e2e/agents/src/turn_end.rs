//! Part 14.35a: what a turn's end is to a person who reads the host from a paired device.
//!
//! An agent's hook reports a turn's end to the worker beneath it, the worker writes it down, and
//! the host turns it into three things the owner can read: a review of the turn at a version of its
//! own, one inbox item that asks for that review, and one change since the owner's last visit. This
//! module is what the part reads from the host and how it judges the three. It holds no
//! connection: a read becomes a [`Page`], and the judge looks at the page alone.
//!
//! The part counts rather than looks up. A read of one review subject answers that subject or
//! nothing, so it cannot show that no other turn was reviewed; the page of a whole session can.
//!
//! Part 14.35g is the same claim for a turn that ends in an agent served through the host's
//! gateway. There the identifier of the turn is the agent's own, which no script knows, so
//! [`gateway_turn`] takes it from two sources that do not come from the review: the turn the host
//! started, and the turns the agent's own record names. Neither the judges of this part nor their
//! failures print a turn's identifier: a failure says counts and flags.

use kr_protocol::attention::{
    AttentionItem, AttentionRule, ReviewState, ReviewSubject, SemanticChange, SemanticChangeKind,
};
use kr_protocol::ids::SessionId;

/// One inbox item, as far as the judge looks at it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemView {
    /// The rule that raised it.
    pub rule: AttentionRule,
    /// The session it belongs to.
    pub session: Option<SessionId>,
    /// Whether the host itself saw the condition.
    pub trusted: bool,
    /// Whether the owner acknowledged it.
    pub acknowledged: bool,
    /// The item's revision.
    pub revision: u64,
}

impl From<&AttentionItem> for ItemView {
    fn from(item: &AttentionItem) -> Self {
        Self {
            rule: item.rule,
            session: item.session_id.0,
            trusted: item.trusted,
            acknowledged: item.acknowledged,
            revision: item.revision.get(),
        }
    }
}

/// What the owner's device read of one session: its page of reviews, its inbox and its changes
/// since the last visit.
#[derive(Clone, Debug)]
pub struct Page {
    /// Every review the session holds.
    pub reviews: Vec<ReviewState>,
    /// The session's inbox, acknowledged items included.
    pub items: Vec<ItemView>,
    /// The kinds of the session's changes since the last visit.
    pub changes: Vec<SemanticChangeKind>,
}

impl Page {
    /// The page a device's three reads make up, for `session`.
    #[must_use]
    pub fn of(
        session: SessionId,
        reviews: Vec<ReviewState>,
        items: &[AttentionItem],
        changes: &[SemanticChange],
    ) -> Self {
        Self {
            reviews,
            items: items.iter().map(ItemView::from).collect(),
            changes: changes
                .iter()
                .filter(|change| change.session_id == session)
                .map(|change| change.kind)
                .collect(),
        }
    }
}

/// A turn's review as the part first saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The review's version.
    pub version: u64,
    /// The inbox item's revision.
    pub revision: u64,
}

/// The turn changes the page holds.
fn turn_changes(page: &Page) -> usize {
    page.changes
        .iter()
        .filter(|kind| **kind == SemanticChangeKind::TurnCompleted)
        .count()
}

/// The review items the page holds for `session`, each other session's left out.
fn review_items(session: SessionId, page: &Page) -> Vec<&ItemView> {
    page.items
        .iter()
        .filter(|item| item.rule == AttentionRule::ReviewReady && item.session == Some(session))
        .collect()
}

/// The one review the page holds, which must be the review of `thread` in `session`.
fn the_review<'a>(
    session: SessionId,
    thread: &str,
    page: &'a Page,
) -> Result<&'a ReviewState, String> {
    let [review] = page.reviews.as_slice() else {
        return Err(format!(
            "one review for the turn the agent ended, and no other: {} found: {:?}",
            page.reviews.len(),
            page.reviews
        ));
    };
    match &review.subject {
        ReviewSubject::CompletedTurn {
            session_id,
            turn_id,
        } if *session_id == session && turn_id.as_str() == thread => Ok(review),
        other => Err(format!(
            "the review is of the thread {thread} in the host's session {session}, and is {other:?}"
        )),
    }
}

/// The first end of a turn: one outstanding review of the thread at a version of at least 1, one
/// trusted inbox item for the session that nobody acknowledged, and one change since the visit.
///
/// # Errors
///
/// Returns what the page holds instead.
pub fn first_turn(session: SessionId, thread: &str, page: &Page) -> Result<Seen, String> {
    let review = the_review(session, thread, page)?;
    if review.current_version.get() < 1 || !review.outstanding {
        return Err(format!(
            "the review is outstanding at a version of at least 1: {review:?}"
        ));
    }
    if review.acknowledged_version.0.is_some() {
        return Err(format!("nobody acknowledged the review: {review:?}"));
    }
    let [item] = review_items(session, page)[..] else {
        return Err(format!(
            "one review item for the session: {:?}",
            review_items(session, page)
        ));
    };
    if !item.trusted || item.acknowledged {
        return Err(format!(
            "the item is trusted and not acknowledged: {item:?}"
        ));
    }
    let changes = turn_changes(page);
    if changes != 1 {
        return Err(format!(
            "one change since the visit for the turn, found {changes}: {:?}",
            page.changes
        ));
    }
    Ok(Seen {
        version: review.current_version.get(),
        revision: item.revision,
    })
}

/// The review after the owner acknowledged `first`: nothing outstanding, what was acknowledged is
/// the version that was read, and the one inbox item that asked for the review is acknowledged too.
///
/// # Errors
///
/// Returns what the page holds instead.
pub fn acknowledged(
    session: SessionId,
    thread: &str,
    first: Seen,
    page: &Page,
) -> Result<(), String> {
    let review = the_review(session, thread, page)?;
    if review.outstanding
        || review.acknowledged_version.0.map(|version| version.get()) != Some(first.version)
        || review.current_version.get() != first.version
    {
        return Err(format!(
            "the review is acknowledged at version {}: {review:?}",
            first.version
        ));
    }
    let [item] = review_items(session, page)[..] else {
        return Err(format!(
            "one review item for the session: {:?}",
            review_items(session, page)
        ));
    };
    if !item.trusted || !item.acknowledged {
        return Err(format!(
            "the item is trusted and acknowledged with the review: {item:?}"
        ));
    }
    Ok(())
}

/// The review after a second end of the turn: a later version, outstanding again, with what was
/// acknowledged still the first version, one trusted item that nobody acknowledged, at a later
/// revision, and two changes.
///
/// # Errors
///
/// Returns what the page holds instead.
pub fn second_turn(
    session: SessionId,
    thread: &str,
    first: Seen,
    page: &Page,
) -> Result<Seen, String> {
    let review = the_review(session, thread, page)?;
    if review.current_version.get() <= first.version || !review.outstanding {
        return Err(format!(
            "a later version than {} that is outstanding: {review:?}",
            first.version
        ));
    }
    if review.acknowledged_version.0.map(|version| version.get()) != Some(first.version) {
        return Err(format!(
            "what was acknowledged is still version {}: {review:?}",
            first.version
        ));
    }
    let [item] = review_items(session, page)[..] else {
        return Err(format!(
            "one review item for the session: {:?}",
            review_items(session, page)
        ));
    };
    if !item.trusted || item.acknowledged {
        return Err(format!(
            "the item is trusted and not acknowledged, as new work: {item:?}"
        ));
    }
    if item.revision <= first.revision {
        return Err(format!(
            "the item is at a later revision than {}: {item:?}",
            first.revision
        ));
    }
    let changes = turn_changes(page);
    if changes != 2 {
        return Err(format!(
            "two changes since the visit for two ends, found {changes}: {:?}",
            page.changes
        ));
    }
    Ok(Seen {
        version: review.current_version.get(),
        revision: item.revision,
    })
}

/// What the page holds of `session`, as counts and flags alone, with the review of the turn the
/// host started told apart from every other: no turn's identifier is in it.
fn held_by(page: &Page, session: SessionId, started: &str) -> String {
    let of_the_start = page
        .reviews
        .iter()
        .filter(|review| {
            matches!(
                &review.subject,
                ReviewSubject::CompletedTurn { session_id, turn_id }
                    if *session_id == session && turn_id.as_str() == started
            )
        })
        .count();
    let outstanding = page
        .reviews
        .iter()
        .filter(|review| review.outstanding)
        .count();
    let acknowledged = page
        .reviews
        .iter()
        .filter(|review| review.acknowledged_version.0.is_some())
        .count();
    let items = review_items(session, page);
    format!(
        "{} review(s), {of_the_start} of the turn the host started, {outstanding} outstanding, \
         {acknowledged} acknowledged; {} review item(s), {} trusted, {} acknowledged; {} turn change(s)",
        page.reviews.len(),
        items.len(),
        items.iter().filter(|item| item.trusted).count(),
        items.iter().filter(|item| item.acknowledged).count(),
        turn_changes(page),
    )
}

/// The first end of a turn that the agent ran behind the host's gateway, judged against two
/// sources that the review does not come from: `started`, the turn the host started, and
/// `agent_turns`, the turns the agent's own record names. The agent ran exactly the one turn the
/// host started and no other, and the page holds the one review of that turn that [`first_turn`]
/// describes.
///
/// # Errors
///
/// Returns what the record and the page hold as counts and flags: never a turn's identifier.
pub fn gateway_turn(
    session: SessionId,
    started: &str,
    agent_turns: &[String],
    page: &Page,
) -> Result<Seen, String> {
    if !matches!(agent_turns, [only] if only == started) {
        return Err(format!(
            "the agent ran exactly the turn the host started and no other: its record names {} \
             turn(s), and the turn the host started is {} of them",
            agent_turns.len(),
            if agent_turns.iter().any(|turn| turn == started) {
                "one"
            } else {
                "not one"
            }
        ));
    }
    first_turn(session, started, page).map_err(|_| {
        format!(
            "one outstanding review of the turn the host started, one trusted item that nobody \
             acknowledged and one change since the visit: the page holds {}",
            held_by(page, session, started)
        )
    })
}

/// The review after the owner acknowledged `first`, for a turn that ended behind the gateway, as
/// [`acknowledged`] judges it.
///
/// # Errors
///
/// Returns what the page holds as counts and flags: never a turn's identifier.
pub fn gateway_acknowledged(
    session: SessionId,
    started: &str,
    first: Seen,
    page: &Page,
) -> Result<(), String> {
    acknowledged(session, started, first, page).map_err(|_| {
        format!(
            "the review of the turn the host started is acknowledged at the version that was read, \
             with nothing outstanding, and its item is acknowledged with it: the page holds {}",
            held_by(page, session, started)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::ids::AgentTurnId;
    use kr_protocol::scalars::{Nullable, U64};

    const THREAD: &str = "4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11";

    /// A session of its own: each call names another one.
    fn session(_which: u8) -> SessionId {
        SessionId::new(kr_ipc::new_uuid())
    }

    fn review(
        session_id: SessionId,
        thread: &str,
        version: u64,
        acknowledged: Option<u64>,
    ) -> ReviewState {
        ReviewState {
            subject: ReviewSubject::CompletedTurn {
                session_id,
                turn_id: AgentTurnId::new(thread).expect("a turn"),
            },
            current_version: U64::new(version),
            acknowledged_version: Nullable(acknowledged.map(U64::new)),
            acknowledged_at_ms: Nullable::null(),
            outstanding: acknowledged != Some(version),
        }
    }

    fn item(of: SessionId, revision: u64) -> ItemView {
        ItemView {
            rule: AttentionRule::ReviewReady,
            session: Some(of),
            trusted: true,
            acknowledged: false,
            revision,
        }
    }

    /// The item as the owner's acknowledgement leaves it.
    fn acknowledged_item(of: SessionId, revision: u64) -> ItemView {
        ItemView {
            acknowledged: true,
            ..item(of, revision)
        }
    }

    fn page(reviews: Vec<ReviewState>, items: Vec<ItemView>, changes: usize) -> Page {
        Page {
            reviews,
            items,
            changes: vec![SemanticChangeKind::TurnCompleted; changes],
        }
    }

    /// The control of every failing page below: the page of one turn that ended once.
    #[test]
    fn one_turn_that_ended_is_one_review_one_item_and_one_change() {
        let here = session(1);
        let seen = first_turn(
            here,
            THREAD,
            &page(vec![review(here, THREAD, 7, None)], vec![item(here, 3)], 1),
        )
        .expect("the page of one turn");
        assert_eq!(
            seen,
            Seen {
                version: 7,
                revision: 3
            }
        );
    }

    /// M1: a judge that accepted no review would pass a host that reviews nothing.
    #[test]
    fn a_page_with_no_review_fails_the_check_of_part_14_35a() {
        let here = session(1);
        assert!(first_turn(here, THREAD, &page(vec![], vec![item(here, 3)], 1)).is_err());
    }

    /// M2: another session's review, another turn's review, or a second review is not the turn's.
    #[test]
    fn a_review_of_another_session_or_turn_or_a_second_review_fails_the_check_of_part_14_35a() {
        let (here, other) = (session(1), session(2));
        let items = vec![item(here, 3)];
        assert!(
            first_turn(
                here,
                THREAD,
                &page(vec![review(other, THREAD, 7, None)], items.clone(), 1)
            )
            .is_err()
        );
        assert!(
            first_turn(
                here,
                THREAD,
                &page(
                    vec![review(here, "another-turn", 7, None)],
                    items.clone(),
                    1
                )
            )
            .is_err()
        );
        let two = vec![
            review(here, THREAD, 7, None),
            review(here, "another-turn", 8, None),
        ];
        assert!(first_turn(here, THREAD, &page(two, items, 1)).is_err());
    }

    /// An item of another session, an untrusted one, a second one or none, and a change count other
    /// than one are each a failure.
    #[test]
    fn a_page_whose_item_or_changes_are_not_the_turns_fails_the_check_of_part_14_35a() {
        let (here, other) = (session(1), session(2));
        let reviews = || vec![review(here, THREAD, 7, None)];
        assert!(first_turn(here, THREAD, &page(reviews(), vec![item(other, 3)], 1)).is_err());
        assert!(first_turn(here, THREAD, &page(reviews(), vec![], 1)).is_err());
        assert!(
            first_turn(
                here,
                THREAD,
                &page(reviews(), vec![item(here, 3), item(here, 4)], 1)
            )
            .is_err()
        );
        let untrusted = ItemView {
            trusted: false,
            ..item(here, 3)
        };
        assert!(first_turn(here, THREAD, &page(reviews(), vec![untrusted], 1)).is_err());
        assert!(first_turn(here, THREAD, &page(reviews(), vec![item(here, 3)], 0)).is_err());
        assert!(first_turn(here, THREAD, &page(reviews(), vec![item(here, 3)], 2)).is_err());
    }

    /// M3: a version that is not later than the first, an acknowledgement that moved, or an item
    /// that kept its revision is not a second end of the turn.
    #[test]
    fn a_second_end_that_is_not_later_fails_the_check_of_part_14_35a() {
        let here = session(1);
        let first = Seen {
            version: 7,
            revision: 3,
        };
        let items = || vec![item(here, 5)];
        let good = page(vec![review(here, THREAD, 9, Some(7))], items(), 2);
        assert_eq!(
            second_turn(here, THREAD, first, &good),
            Ok(Seen {
                version: 9,
                revision: 5
            })
        );
        let same = page(vec![review(here, THREAD, 7, Some(7))], items(), 2);
        assert!(second_turn(here, THREAD, first, &same).is_err());
        let moved = page(vec![review(here, THREAD, 9, Some(9))], items(), 2);
        assert!(second_turn(here, THREAD, first, &moved).is_err());
        let kept = page(
            vec![review(here, THREAD, 9, Some(7))],
            vec![item(here, 3)],
            2,
        );
        assert!(second_turn(here, THREAD, first, &kept).is_err());
        let one_change = page(vec![review(here, THREAD, 9, Some(7))], items(), 1);
        assert!(second_turn(here, THREAD, first, &one_change).is_err());
    }

    /// An acknowledgement leaves nothing outstanding at the version that was read, and nothing else.
    #[test]
    fn a_review_still_outstanding_after_the_acknowledgement_fails_the_check_of_part_14_35a() {
        let here = session(1);
        let first = Seen {
            version: 7,
            revision: 3,
        };
        let items = vec![acknowledged_item(here, 3)];
        let done = page(vec![review(here, THREAD, 7, Some(7))], items.clone(), 1);
        assert_eq!(acknowledged(here, THREAD, first, &done), Ok(()));
        let open = page(vec![review(here, THREAD, 7, None)], items, 1);
        assert!(acknowledged(here, THREAD, first, &open).is_err());
    }

    /// The acknowledgement of a review acknowledges the inbox item that asked for it: a page whose
    /// item is still open, is not the host's, is another session's, is missing or is doubled is not
    /// that.
    #[test]
    fn an_item_that_the_acknowledgement_left_open_fails_the_check_of_part_14_35a() {
        let (here, other) = (session(1), session(2));
        let first = Seen {
            version: 7,
            revision: 3,
        };
        let reviews = || vec![review(here, THREAD, 7, Some(7))];
        assert!(
            acknowledged(
                here,
                THREAD,
                first,
                &page(reviews(), vec![item(here, 3)], 1)
            )
            .is_err()
        );
        assert!(acknowledged(here, THREAD, first, &page(reviews(), vec![], 1)).is_err());
        let untrusted = ItemView {
            trusted: false,
            ..acknowledged_item(here, 3)
        };
        assert!(acknowledged(here, THREAD, first, &page(reviews(), vec![untrusted], 1)).is_err());
        let elsewhere = vec![acknowledged_item(other, 3)];
        assert!(acknowledged(here, THREAD, first, &page(reviews(), elsewhere, 1)).is_err());
        let two = vec![acknowledged_item(here, 3), acknowledged_item(here, 4)];
        assert!(acknowledged(here, THREAD, first, &page(reviews(), two, 1)).is_err());
    }

    /// A second end of the turn is new work: its item is the host's and nobody acknowledged it.
    #[test]
    fn a_second_end_whose_item_is_acknowledged_or_untrusted_fails_the_check_of_part_14_35a() {
        let here = session(1);
        let first = Seen {
            version: 7,
            revision: 3,
        };
        let reviews = || vec![review(here, THREAD, 9, Some(7))];
        let seen = acknowledged_item(here, 5);
        assert!(second_turn(here, THREAD, first, &page(reviews(), vec![seen], 2)).is_err());
        let untrusted = ItemView {
            trusted: false,
            ..item(here, 5)
        };
        assert!(second_turn(here, THREAD, first, &page(reviews(), vec![untrusted], 2)).is_err());
    }

    /// Each of the first end's checks refuses a page that every other check accepts.
    #[test]
    fn a_first_end_that_breaks_one_check_alone_fails_the_check_of_part_14_35a() {
        let here = session(1);
        let items = || vec![item(here, 3)];
        let reviews = [
            // not outstanding, though nobody acknowledged it
            ReviewState {
                outstanding: false,
                ..review(here, THREAD, 7, None)
            },
            // outstanding at version 0
            review(here, THREAD, 0, None),
            // outstanding, though a version was acknowledged
            ReviewState {
                outstanding: true,
                ..review(here, THREAD, 7, Some(7))
            },
        ];
        for one in reviews {
            assert!(first_turn(here, THREAD, &page(vec![one], items(), 1)).is_err());
        }
        let open = vec![review(here, THREAD, 7, None)];
        let done = vec![acknowledged_item(here, 3)];
        assert!(first_turn(here, THREAD, &page(open, done, 1)).is_err());
    }

    /// Each of the acknowledgement's checks on the review refuses a page that every other check
    /// accepts.
    #[test]
    fn an_acknowledgement_that_breaks_one_check_alone_fails_the_check_of_part_14_35a() {
        let here = session(1);
        let first = Seen {
            version: 7,
            revision: 3,
        };
        let items = || vec![acknowledged_item(here, 3)];
        let reviews = [
            // still outstanding
            ReviewState {
                outstanding: true,
                ..review(here, THREAD, 7, Some(7))
            },
            // another version was acknowledged
            ReviewState {
                outstanding: false,
                ..review(here, THREAD, 7, Some(6))
            },
            // the review moved to another version
            ReviewState {
                outstanding: false,
                ..review(here, THREAD, 8, Some(7))
            },
        ];
        for one in reviews {
            assert!(acknowledged(here, THREAD, first, &page(vec![one], items(), 1)).is_err());
        }
    }

    /// Each of the second end's checks on the review refuses a page that every other check accepts.
    #[test]
    fn a_second_end_that_breaks_one_check_alone_fails_the_check_of_part_14_35a() {
        let here = session(1);
        let first = Seen {
            version: 7,
            revision: 3,
        };
        let items = || vec![item(here, 5)];
        let reviews = [
            // outstanding at the first version, not later
            ReviewState {
                outstanding: true,
                ..review(here, THREAD, 7, Some(7))
            },
            // later, but not outstanding
            ReviewState {
                outstanding: false,
                ..review(here, THREAD, 9, Some(7))
            },
            // later and outstanding, but another version was acknowledged
            review(here, THREAD, 9, Some(8)),
        ];
        for one in reviews {
            assert!(second_turn(here, THREAD, first, &page(vec![one], items(), 2)).is_err());
        }
    }

    /// The turn the host started, and another turn, as the agent's own record names them.
    const STARTED: &str = "9c2d41b0-5f3e-4a6b-8d7c-1e0f2a3b4c5d";
    const OTHER: &str = "0b7e55aa-6c41-4f08-9e12-7d3a8c6f1b24";

    /// The page of one review of `turn`, with its item and one change.
    fn one_turn_page(here: SessionId, turn: &str) -> Page {
        page(vec![review(here, turn, 7, None)], vec![item(here, 3)], 1)
    }

    /// Whether a failure text names either turn: a turn's identifier is in no failure text, since a
    /// real agent's identifier is its own.
    fn names_a_turn(why: &str) -> bool {
        why.contains(STARTED) || why.contains(OTHER)
    }

    /// The control of the gateway units: the one turn that the host started, that the agent's
    /// record names alone, and that the page holds as one review, one item and one change.
    #[test]
    fn a_gateway_turn_that_the_agent_ran_once_is_one_review_one_item_and_one_change() {
        let here = session(1);
        let seen = gateway_turn(
            here,
            STARTED,
            &[STARTED.to_owned()],
            &one_turn_page(here, STARTED),
        )
        .expect("the page of the one turn the agent ran");
        assert_eq!(
            seen,
            Seen {
                version: 7,
                revision: 3
            }
        );
    }

    /// A record that names another turn than the one the host started is not the turn's, though the
    /// review is of the turn the host started.
    #[test]
    fn a_record_that_names_another_turn_than_the_one_started_fails_the_check_of_part_14_35g() {
        let here = session(1);
        let why = gateway_turn(
            here,
            STARTED,
            &[OTHER.to_owned()],
            &one_turn_page(here, STARTED),
        )
        .expect_err("a record of another turn fails the check");
        assert!(!names_a_turn(&why), "a failure names no turn: {why}");
    }

    /// A record of two turns is not the one turn the host started, whichever order it names them
    /// in, though the page holds one review of the started turn.
    #[test]
    fn two_turns_in_the_record_and_one_review_fail_the_check_of_part_14_35g() {
        let here = session(1);
        let page = one_turn_page(here, STARTED);
        for record in [[STARTED, OTHER], [OTHER, STARTED]] {
            let record = record.map(str::to_owned);
            let why = gateway_turn(here, STARTED, &record, &page)
                .expect_err("a record of two turns fails the check");
            assert!(!names_a_turn(&why), "a failure names no turn: {why}");
        }
    }

    /// A record that names no turn shows no turn that the agent ran.
    #[test]
    fn an_empty_record_fails_the_check_of_part_14_35g() {
        let here = session(1);
        let why = gateway_turn(here, STARTED, &[], &one_turn_page(here, STARTED))
            .expect_err("an empty record fails the check");
        assert!(!names_a_turn(&why), "a failure names no turn: {why}");
    }

    /// A page that is not the one review of the started turn fails with counts and flags: the
    /// review of another turn, a second review, a review that is not outstanding, and no change.
    #[test]
    fn a_gateway_page_that_fails_says_no_turn_identifier_in_its_failure() {
        let here = session(1);
        let record = [STARTED.to_owned()];
        let items = || vec![item(here, 3)];
        let settled = ReviewState {
            outstanding: false,
            ..review(here, STARTED, 7, None)
        };
        let pages = [
            page(vec![review(here, OTHER, 7, None)], items(), 1),
            page(
                vec![review(here, STARTED, 7, None), review(here, OTHER, 8, None)],
                items(),
                1,
            ),
            page(vec![settled], items(), 1),
            page(vec![review(here, STARTED, 7, None)], items(), 0),
        ];
        for one in &pages {
            let why = gateway_turn(here, STARTED, &record, one)
                .expect_err("a page that is not the one review fails the check");
            assert!(!names_a_turn(&why), "a failure names no turn: {why}");
        }
    }

    /// The acknowledgement of a gateway turn is judged as any turn's, and its failure says no turn's
    /// identifier.
    #[test]
    fn a_gateway_acknowledgement_that_fails_says_no_turn_identifier_in_its_failure() {
        let here = session(1);
        let first = Seen {
            version: 7,
            revision: 3,
        };
        let done = page(
            vec![review(here, STARTED, 7, Some(7))],
            vec![acknowledged_item(here, 3)],
            1,
        );
        assert_eq!(gateway_acknowledged(here, STARTED, first, &done), Ok(()));
        let open = page(
            vec![review(here, STARTED, 7, None)],
            vec![acknowledged_item(here, 3)],
            1,
        );
        let why = gateway_acknowledged(here, STARTED, first, &open)
            .expect_err("a review still outstanding fails the check");
        assert!(!names_a_turn(&why), "a failure names no turn: {why}");
        let elsewhere = page(
            vec![review(here, OTHER, 7, Some(7))],
            vec![acknowledged_item(here, 3)],
            1,
        );
        let why = gateway_acknowledged(here, STARTED, first, &elsewhere)
            .expect_err("a review of another turn fails the check");
        assert!(!names_a_turn(&why), "a failure names no turn: {why}");
    }
}
