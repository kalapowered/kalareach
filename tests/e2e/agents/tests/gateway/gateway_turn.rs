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
//! the host started. No turn's identifier is printed or recorded.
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
            // `started` is the host's own reading of the turn it started, from the binding and not
            // from the review; `record` is the turns the agent's own record names.
            let (thread, started, record, charged) = match &ctx.route {
                Route::StandIn => {
                    let running = session.binding_until(
                        instance,
                        "the stream names the conversation's thread and the turn that runs",
                        |binding| {
                            thread_of(binding).as_deref() == Some("thread-1")
                                && binding.turn_id.0.is_some()
                                && unsuspended(binding)
                        },
                    );
                    let started = text_of(&running.turn_id).expect("the binding names the turn");
                    releases(ctx);
                    let _ = session.binding_until(instance, "the turn ends", |binding| {
                        names(binding, "thread-1", None)
                    });
                    // The stand-in names its one turn itself.
                    ("thread-1".to_owned(), started, vec!["turn-1".to_owned()], 0)
                }
                Route::Real(real) => {
                    let idle = session.binding_until(
                        instance,
                        "the stream names a thread and no turn",
                        |binding| {
                            binding.thread_id.0.is_some()
                                && binding.turn_id.0.is_none()
                                && unsuspended(binding)
                        },
                    );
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
                                "the device's prompt is carried: {why:?}\n{}",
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
                    let _ = session.binding_settled_until(
                        instance,
                        "the host's turn ends on the thread it ran on",
                        Some(&thread),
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
            session.binding_stays_on(
                instance,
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
                .unwrap_or_else(|why| panic!("review.acknowledge: {why}"));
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
            serde_json::json!({
                "arm": arm(ctx),
                "route": "the bundled Codex package behind the gateway",
                "package": {
                    "version": bundle.version(),
                    "manifest_digest": bundle.manifest_digest(),
                    "same_bytes": same.is_ok(),
                },
                "record": { "new_turns": record.len() },
                "started_is_the_record_turn": record == [started.clone()],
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
            })
        },
    );
}
