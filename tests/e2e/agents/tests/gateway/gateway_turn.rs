//! Part 14.35g: the end of a turn that the agent ran behind the host's gateway is one review, one
//! inbox item and one change since the visit, read from a paired owner device.
//!
//! The agent is Codex, served through the gateway by the Codex package that the repository
//! bundles. The host reads the application server's own `turn.completed`, the worker queues it for
//! the turn that runs in the bound conversation, and the host turns it into a review of that turn at
//! a version of its own, one inbox item that asks for the review, and one change since the owner's
//! last visit. This part reads all three from the device, as the page of the whole session, so that
//! a review of a turn that was never to be reviewed is counted (the terminal's own helper thread
//! for the conversation's title is one such).
//!
//! Where the turn's identifier comes from is the point of the part. The review is keyed by the
//! identifier the agent's own server gives its turn, which no script knows. The case reads it from
//! two sources that are not the review: the turn the host started, and the turns the agent's own
//! record names, and the judge ([`gateway_turn`]) requires the agent to have run exactly the one turn
//! the host started. No turn's identifier is recorded. The case's own waits and failure texts print
//! no thread and no turn: a wait that gives up says which wait it was, and a refused request says
//! the code the host refused with and not the host's message, which names the turn (on a real
//! route the binding names Codex's thread and turn). The helpers the case shares with other cases
//! (the start of the agent, the page read, the terminal's screen) print their own failure texts.
//!
//! The first statement of the case, on either route, is that the host installed the bundled Codex
//! package: the manifest's digest is the bundle index's and the lock's, and every file is the
//! bundle's, byte for byte. A host that installed another package ends the case there, before any
//! turn starts or is charged.
//!
//! Arms: on the stand-in route the terminal and server are the application stand-in's, which starts
//! its one turn at launch, and nothing is charged. On a real route the turn is the device's prompt
//! to the pinned build, charged before it is sent.

use super::*;

use kr_e2e_agents::bundle::Bundled;
use kr_e2e_agents::turn_end::{gateway_acknowledged, gateway_turn};
use kr_protocol::attention::{ReviewAcknowledgeParams, ReviewAcknowledgeResult, ReviewSubject};

use super::package::{installed_digest, installed_directory};
use super::staged_b::HELD_TURN;
use super::staged_c::{Turns, turns_as_planned};
use super::turn_end::page_within;

/// The route as the case's own record names it.
fn arm(ctx: &Context) -> &'static str {
    match ctx.route {
        Route::StandIn => "stand-in",
        Route::Real(_) => "pinned build",
    }
}

/// What the case's failure text says of a request the host did not carry out: the code the host
/// refused with, or that no refusal came, and never the host's message, which names the subject of
/// the request (for a turn's review, the turn).
fn request_failure(why: &RequestError) -> String {
    match why {
        RequestError::Unanswered(_) => "nothing answered in time".to_owned(),
        RequestError::Client(_) => match why.refusal() {
            Some(code) => format!("the host refused with {}", code.as_str()),
            None => "the client failed before the host answered".to_owned(),
        },
    }
}

/// What one read of the binding means to a wait of the case. A wait says which wait it was and what
/// failed, and never the binding, which on a real route names Codex's thread and turn.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The read counts: the wait is over.
    Done,
    /// The read does not count yet: read again.
    Again,
    /// The wait fails, with why.
    Failed(String),
}

/// A read of the host's binding for the instance the case started.
type Read<'a> = &'a dyn Fn() -> Result<AgentBindingState, RequestError>;

/// Reads the binding with `read` until `step` is [`Step::Done`] of a read, within `bound`.
fn read_until(
    read: Read<'_>,
    why: &str,
    bound: Duration,
    step: impl Fn(&AgentBindingState) -> Step,
) -> Result<AgentBindingState, String> {
    let started = Instant::now();
    loop {
        let binding = read().map_err(|failed| {
            format!(
                "{why}: the binding is not read: {}",
                request_failure(&failed)
            )
        })?;
        match step(&binding) {
            Step::Done => return Ok(binding),
            Step::Failed(what) => return Err(format!("{why}: {what}")),
            Step::Again if started.elapsed() >= bound => {
                return Err(format!(
                    "{why}: the binding did not come to that state within {bound:?}"
                ));
            }
            Step::Again => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Reads the binding with `read` for `span`, and fails on the first read that `step` fails.
/// [`Step::Done`] and [`Step::Again`] both pass.
fn read_for(
    read: Read<'_>,
    why: &str,
    span: Duration,
    step: impl Fn(&AgentBindingState) -> Step,
) -> Result<(), String> {
    let until = Instant::now() + span;
    while Instant::now() < until {
        let binding = read().map_err(|failed| {
            format!(
                "{why}: the binding is not read: {}",
                request_failure(&failed)
            )
        })?;
        if let Step::Failed(what) = step(&binding) {
            return Err(format!("{why}: {what}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// The step of a wait that stays on the conversation `thread`: a read is [`Step::Done`] where rich
/// work is available on that thread, [`Step::Again`] while rich work is held for a request in
/// flight within its bound, and fails on any other read. The failure names neither thread: the
/// thread is checked here, and not by the watch, whose text for another thread names both.
fn on_thread(thread: &str) -> impl Fn(&AgentBindingState) -> Step {
    let watch = InFlightWatch::new(None);
    let thread = thread.to_owned();
    move |binding| {
        if thread_of(binding).as_deref() != Some(thread.as_str()) {
            return Step::Failed(
                "the binding names a thread other than the conversation's".to_owned(),
            );
        }
        match watch.judge(binding, Instant::now()) {
            Verdict::Open => Step::Done,
            Verdict::Waiting => Step::Again,
            Verdict::Failed(_) => Step::Failed(
                "rich work is suspended, or was held for a request in flight past its bound"
                    .to_owned(),
            ),
        }
    }
}

/// The step of a wait that keeps the conversation `thread` as it is: as [`on_thread`], and a read
/// that names a turn fails too.
fn kept_on(thread: &str) -> impl Fn(&AgentBindingState) -> Step {
    let on = on_thread(thread);
    move |binding| match on(binding) {
        Step::Done if binding.turn_id.0.is_some() => Step::Failed("a turn runs".to_owned()),
        other => other,
    }
}

/// Reads the binding until `holds`, and stops the case at once where the wait fails.
fn binding_until(
    read: Read<'_>,
    why: &str,
    holds: impl Fn(&AgentBindingState) -> bool,
) -> AgentBindingState {
    read_until(read, why, LIVENESS, |binding| {
        if holds(binding) {
            Step::Done
        } else {
            Step::Again
        }
    })
    .unwrap_or_else(|failure| panic!("{failure}"))
}

/// As [`binding_until`], on the conversation `thread`, with rich work available.
fn binding_settled_until(
    read: Read<'_>,
    why: &str,
    thread: &str,
    holds: impl Fn(&AgentBindingState) -> bool,
) -> AgentBindingState {
    let on = on_thread(thread);
    read_until(read, why, LIVENESS, |binding| match on(binding) {
        Step::Done if !holds(binding) => Step::Again,
        other => other,
    })
    .unwrap_or_else(|failure| panic!("{failure}"))
}

/// Reads the binding for [`HELPER_FLOW`] and fails on any read that does not name `thread` with no
/// turn and rich work available, or held for a request in flight within its bound.
fn binding_stays_on(read: Read<'_>, why: &str, thread: &str) {
    read_for(read, why, HELPER_FLOW, kept_on(thread)).unwrap_or_else(|failure| panic!("{failure}"));
}

/// Part 14.35g: a turn that ends in the bundled Codex, behind the gateway.
///
/// KR-REQ-14.35, KR-REQ-18.01 and KR-REQ-25.04, the turn half: a turn that ends in Codex, installed
/// from the package the repository bundles and served through the host's gateway, is one review at
/// a version of its own, one inbox item and one change since the visit, and the review is of the
/// turn the host started and the agent's own record names, with no other review of the session; the
/// owner's acknowledgement of that version clears the review and its item.
#[test]
fn gateway_a_turn_that_ends_in_the_bundled_codex_is_one_review_one_item_and_one_change() {
    const TEST: &str =
        "gateway_a_turn_that_ends_in_the_bundled_codex_is_one_review_one_item_and_one_change";
    run_case(
        "staged-14-35g",
        "14.35g",
        TEST,
        HELD_TURN,
        |ctx, session| {
            let session_id = session.session_id();
            let remote = &session.remote;
            // The package the host installed is the bundle's, before any turn starts.
            let bundle = Bundled::codex();
            let environment = session.host.environment();
            let digest = installed_digest(&ctx.subject, environment);
            assert_eq!(
                digest,
                bundle.manifest_digest(),
                "the host installed the package whose manifest digest the bundle's index and lock name"
            );
            let same = bundle.same_bytes(&installed_directory(&ctx.subject, environment));
            assert!(
                same.is_ok(),
                "the host installed the bundled package's files, byte for byte: {same:?}"
            );

            let instance = session.starts_the_agent(&[], None, &[]);
            // The case's own waits read the binding through this, and say nothing of it when they
            // fail: on a real route it names Codex's thread and turn.
            let read = || {
                ctx.requests_capabilities(remote, session_id, instance)
                    .map(|capabilities| capabilities.binding)
            };
            // `started` is the host's own reading of the turn it started, from the binding and not
            // from the review; `record` is the turns the agent's own record names.
            let (thread, started, record, charged) = match &ctx.route {
                Route::StandIn => {
                    let running = binding_until(
                        &read,
                        "the stream names the conversation's thread and the turn that runs",
                        |binding| {
                            thread_of(binding).as_deref() == Some("thread-1")
                                && binding.turn_id.0.is_some()
                                && unsuspended(binding)
                        },
                    );
                    let started = text_of(&running.turn_id).expect("the binding names the turn");
                    releases(ctx);
                    let _ = binding_until(&read, "the turn ends", |binding| {
                        names(binding, "thread-1", None)
                    });
                    // The stand-in names its one turn itself.
                    ("thread-1".to_owned(), started, vec!["turn-1".to_owned()], 0)
                }
                Route::Real(real) => {
                    let idle =
                        binding_until(&read, "the stream names a thread and no turn", |binding| {
                            binding.thread_id.0.is_some()
                                && binding.turn_id.0.is_none()
                                && unsuspended(binding)
                        });
                    let thread = thread_of(&idle).expect("the idle binding names a thread");
                    // The agent's record before the charge: what it gains is the turn the device's
                    // prompt starts.
                    let record_now = || {
                        turns_recorded(
                            &real.account,
                            ctx.run.root(),
                            ctx.run.pin(),
                            &real.record_location(&ctx.run),
                        )
                        .unwrap_or_else(|why| panic!("the agent's record is not whole: {why}"))
                    };
                    let baseline = record_now();
                    let marked = mark();
                    let root = ctx.run.root().display().to_string();
                    let (question, sum) = session.person.asks(&[&marked, &root]);
                    let mut turns = Turns::new(ctx, real, "14.35g");
                    real.charge(&ctx.run, "14.35g", "a prompt from a device");
                    turns.charged += 1;
                    turns.submitted += 1;
                    let before = session.person.window.screen();
                    let answer = ctx
                        .prompts(
                            remote,
                            session_id,
                            instance,
                            &idle,
                            &format!("({marked}) {question}"),
                        )
                        .unwrap_or_else(|why| {
                            panic!(
                                "the device's prompt is carried: {}\n{}",
                                request_failure(&why),
                                session.diagnosis()
                            )
                        });
                    assert!(answer.turn_id.0.is_some(), "the host started a turn");
                    let started = text_of(&answer.turn_id).expect("the host's answer names a turn");
                    let _ = session.person.sees_the_sum(
                        &sum,
                        &before,
                        "the terminal shows the turn the host started",
                    );
                    let _ = binding_settled_until(
                        &read,
                        "the host's turn ends on the thread it ran on",
                        &thread,
                        |binding| binding.turn_id.0.is_none(),
                    );
                    turns_as_planned(turns.charged, turns.submitted, 1)
                        .unwrap_or_else(|why| panic!("the part's turns: {why}"));
                    // The record is written by the agent, which may be a moment behind the host.
                    let waited = Instant::now();
                    let (after, new) = loop {
                        let after = record_now();
                        let new = new_turns(&baseline, &after);
                        if new >= 1 || waited.elapsed() >= LIVENESS {
                            break (after, new);
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    };
                    let record = after.identities.uuids_not_in(&baseline.identities);
                    assert_eq!(
                        new,
                        u64::try_from(record.len()).unwrap_or(u64::MAX),
                        "every turn the agent's record gained names itself by a UUID"
                    );
                    (thread, started, record, turns.charged)
                }
            };
            // What the terminal does on a thread of its own for the conversation's title has ended
            // before the page is read, so that a review of its turn would be on the page.
            binding_stays_on(
                &read,
                "the terminal's own helper thread leaves the conversation as it was",
                &thread,
            );
            let page = page_within(ctx, remote, session_id, |page| {
                !page.reviews.is_empty() && !page.items.is_empty() && !page.changes.is_empty()
            });
            let first_read = gateway_turn(session_id, &started, &record, &page);
            assert!(
                first_read.is_ok(),
                "one review for the turn the agent ran: {first_read:?}"
            );
            let seen = first_read.expect("judged above");
            let review = page.reviews[0].clone();
            let review_is_the_start = matches!(
                &review.subject,
                ReviewSubject::CompletedTurn { turn_id, .. } if turn_id.as_str() == started
            );

            // The owner reads the review and acknowledges the version it read.
            let acknowledgement: ReviewAcknowledgeResult = ctx
                .runtime
                .block_on(remote.mutate(
                    Method::ReviewAcknowledge,
                    ActionTarget {
                        environment_id: remote.environment_id(),
                        session_id: Nullable::some(session_id),
                        session_epoch: Nullable::some(SessionEpoch::V1),
                        application_instance_id: Nullable::null(),
                        agent_binding_revision: Nullable::null(),
                    },
                    &ReviewAcknowledgeParams {
                        session_id,
                        subject: review.subject.clone(),
                        version: review.current_version,
                    },
                ))
                .unwrap_or_else(|why| panic!("review.acknowledge: {}", request_failure(&why)));
            assert!(
                !acknowledgement.review.outstanding,
                "the acknowledged version leaves nothing outstanding"
            );
            let after = page_within(ctx, remote, session_id, |page| {
                page.reviews.iter().any(|review| !review.outstanding)
            });
            let acknowledged_read = gateway_acknowledged(session_id, &started, seen, &after);
            assert!(
                acknowledged_read.is_ok(),
                "the acknowledgement: {acknowledged_read:?}"
            );
            // What the case read of the agent's record: on the stand-in route nothing, since the
            // stand-in names its own turn, and on a real route the turns the record gained.
            let record_read = match &ctx.route {
                Route::StandIn => {
                    serde_json::json!({ "read": false, "turn": "named by the stand-in itself" })
                }
                Route::Real(_) => serde_json::json!({ "read": true, "new_turns": record.len() }),
            };
            let mut outcome = serde_json::json!({
                "arm": arm(ctx),
                "route": "the bundled Codex package behind the gateway",
                "package": {
                    "version": bundle.version(),
                    "manifest_digest": bundle.manifest_digest(),
                    "same_bytes": same.is_ok(),
                },
                "record": record_read,
                "started_is_the_review_turn": review_is_the_start,
                "reviews": page.reviews.len(),
                "items": page.items.len(),
                "changes": page.changes.len(),
                "versions": { "first": seen.version },
                "outstanding_after": after.reviews[0].outstanding,
                "acknowledged_version": acknowledgement
                    .review
                    .acknowledged_version
                    .0
                    .map(|version| version.get()),
                "turns": { "charged": charged, "submitted": charged },
            });
            if matches!(ctx.route, Route::Real(_)) {
                outcome["started_is_the_record_turn"] = (record == [started.clone()]).into();
            }
            outcome
        },
    );
}

/// The failure texts of the case's own waits and requests name no thread and no turn: on a real
/// route the binding and the host's messages name the thread and the turn that Codex's server gave.
mod failure_texts {
    use super::*;

    use kr_client::ClientError;
    use kr_protocol::error::ProtocolError;

    const THREAD: &str = "019e5a10-0000-7000-8000-00000000c0de";
    const OTHER_THREAD: &str = "019e5a10-0000-7000-8000-00000000d1ce";
    const TURN: &str = "019e5a10-0000-7000-8000-00000000beef";
    const SESSION: &str = "019e5a10-0000-7000-8000-00000000f00d";
    const BOUND: Duration = Duration::from_millis(250);

    /// A binding that names `thread` and `turn`, suspended for `reason` where one is given.
    fn a_binding_naming(
        thread: &str,
        turn: Option<&str>,
        reason: Option<&str>,
    ) -> AgentBindingState {
        serde_json::from_value(serde_json::json!({
            "binding_revision": 1,
            "thread_id": thread,
            "turn_id": turn,
            "profile_id": null,
            "mode": "gateway",
            "rich_mutations_suspended": reason.is_some(),
            "suspension_reason": reason,
        }))
        .expect("a binding")
    }

    /// The host's refusal of a request about the turn, as it words it: the subject key of the turn.
    fn the_host_refuses() -> RequestError {
        RequestError::Client(ClientError::Host(ProtocolError::new(
            ErrorCode::SessionClosed,
            format!("the review of turn|{SESSION}|{TURN} on {THREAD} is refused"),
        )))
    }

    /// `text` holds no identifier of the synthetic thread, other thread, turn or session.
    fn names_none(text: &str) {
        for id in [THREAD, OTHER_THREAD, TURN, SESSION] {
            assert!(!text.contains(id), "the text names {id}: {text}");
        }
    }

    #[test]
    fn a_refused_request_is_told_by_the_hosts_code_and_not_by_its_message() {
        let told = request_failure(&the_host_refuses());
        assert!(told.contains(ErrorCode::SessionClosed.as_str()), "{told}");
        names_none(&told);
    }

    #[test]
    fn a_request_that_nothing_answered_is_told_without_the_text_it_carried() {
        let told = request_failure(&RequestError::Unanswered(format!(
            "the read of {TURN} on {THREAD} was not answered within 30s"
        )));
        assert!(!told.is_empty());
        names_none(&told);
    }

    #[test]
    fn a_failed_read_of_the_binding_says_which_wait_and_the_code_of_the_refusal() {
        let failed = read_until(&|| Err(the_host_refuses()), "the turn ends", BOUND, |_| {
            Step::Again
        })
        .expect_err("the read fails");
        assert!(failed.starts_with("the turn ends"), "{failed}");
        assert!(
            failed.contains(ErrorCode::SessionClosed.as_str()),
            "{failed}"
        );
        names_none(&failed);
    }

    #[test]
    fn a_wait_that_gives_up_says_which_wait_and_not_the_binding_it_read() {
        let gave_up = read_until(
            &|| Ok(a_binding_naming(THREAD, Some(TURN), None)),
            "the turn ends",
            BOUND,
            |_| Step::Again,
        )
        .expect_err("the wait gives up");
        assert!(gave_up.starts_with("the turn ends"), "{gave_up}");
        names_none(&gave_up);
    }

    #[test]
    fn a_wait_that_a_read_of_another_thread_fails_names_neither_thread() {
        let failed = read_for(
            &|| Ok(a_binding_naming(OTHER_THREAD, None, None)),
            "the helper thread leaves the conversation as it was",
            BOUND,
            kept_on(THREAD),
        )
        .expect_err("the read names another thread");
        assert!(failed.starts_with("the helper thread"), "{failed}");
        names_none(&failed);
    }

    #[test]
    fn a_suspension_fails_a_wait_without_the_binding_that_says_it() {
        let on = on_thread(THREAD);
        let failed = read_until(
            &|| {
                Ok(a_binding_naming(
                    THREAD,
                    Some(TURN),
                    Some("a method the table does not list was sent"),
                ))
            },
            "the turn ends",
            BOUND,
            &on,
        )
        .expect_err("rich work is suspended");
        assert!(failed.contains("suspended"), "{failed}");
        names_none(&failed);
    }

    #[test]
    fn a_turn_that_runs_while_the_conversation_is_kept_fails_without_naming_it() {
        let failed = read_for(
            &|| Ok(a_binding_naming(THREAD, Some(TURN), None)),
            "the helper thread leaves the conversation as it was",
            BOUND,
            kept_on(THREAD),
        )
        .expect_err("a turn runs");
        assert!(failed.contains("a turn runs"), "{failed}");
        names_none(&failed);
    }

    #[test]
    fn a_wait_ends_on_the_read_it_waits_for_and_a_kept_conversation_passes() {
        let idle = a_binding_naming(THREAD, None, None);
        let on = on_thread(THREAD);
        assert_eq!(on(&idle), Step::Done);
        let read = || Ok(a_binding_naming(THREAD, None, None));
        let found = read_until(&read, "the stream names a thread", BOUND, &on)
            .expect("the read is the one waited for");
        assert_eq!(thread_of(&found).as_deref(), Some(THREAD));
        assert_eq!(
            read_for(&read, "the conversation is kept", BOUND, kept_on(THREAD)),
            Ok(())
        );
    }
}
