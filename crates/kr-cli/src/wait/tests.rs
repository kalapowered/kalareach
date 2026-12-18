//! The wait's engine, driven by a door and a link that follow a script: what each question is
//! answered, how many connections are made, and what the registry says. The clock is the real one
//! with short bounds, or one moved by hand where a case is about the deadline.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kr_client::shown::Said as _;
use kr_protocol::ids::SessionId;
use kr_protocol::scalars::{DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_transport::clock::{ContinuousClock, ManualClock, SystemContinuousClock};

use super::*;

/// What a scripted link does with one question.
enum Reply {
    Answer(SessionCommandResultResult),
    Lost,
    Refused(ErrorCode),
    /// Never answers: the question is held until the engine's bound ends it.
    Silence,
    /// Answers nothing for the time given, and then the link breaks: a question that the engine
    /// bounds is ended long before, and one that it does not bound is held all that time.
    Held(Duration),
    /// Moves the clock by hand, then answers.
    After(Duration, SessionCommandResultResult),
}

/// A stage of the engine that a case can make late.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Locate,
    Open,
    Registry,
}

#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    asked: Mutex<Vec<SessionCommandResultParams>>,
    opens: Mutex<VecDeque<std::result::Result<(), Unopened>>>,
    opened: AtomicUsize,
    registry: Mutex<VecDeque<Standing>>,
    locates: Mutex<VecDeque<Located>>,
    clock: ManualClock,
    /// The stage whose reply comes after the time is up.
    late: Mutex<Option<Stage>>,
}

impl Script {
    /// Moves the clock by hand, past any deadline of a case, when `stage` is the late one.
    fn pause(&self, stage: Stage) {
        if *self.late.lock().expect("the script") == Some(stage) {
            self.clock.advance(Duration::from_secs(30));
        }
    }
}

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([4; 16]))
}

struct Door(Arc<Script>);

struct ScriptedLink(Arc<Script>);

impl Link for ScriptedLink {
    async fn ask_how_it_ended(
        &mut self,
        params: &SessionCommandResultParams,
    ) -> std::result::Result<SessionCommandResultResult, Failure> {
        self.0
            .asked
            .lock()
            .expect("the script")
            .push(params.clone());
        let next = self.0.replies.lock().expect("the script").pop_front();
        match next.unwrap_or(Reply::Silence) {
            Reply::Answer(answer) => Ok(answer),
            Reply::Lost => Err(Failure::Lost),
            Reply::Refused(code) => Err(Failure::Refused(ProtocolError::new(code, "refused"))),
            Reply::Silence => std::future::pending().await,
            Reply::Held(time) => {
                tokio::time::sleep(time).await;
                Err(Failure::Lost)
            }
            Reply::After(time, answer) => {
                self.0.clock.advance(time);
                Ok(answer)
            }
        }
    }
}

impl super::Door for Door {
    type Link = ScriptedLink;

    async fn locate(&self) -> Result<Located> {
        self.0.pause(Stage::Locate);
        Ok(self
            .0
            .locates
            .lock()
            .expect("the script")
            .pop_front()
            .unwrap_or(Located::Live(session())))
    }

    async fn open(&self, _session_id: SessionId) -> std::result::Result<ScriptedLink, Unopened> {
        self.0.pause(Stage::Open);
        self.0.opened.fetch_add(1, Ordering::SeqCst);
        let next = self.0.opens.lock().expect("the script").pop_front();
        next.unwrap_or(Ok(()))
            .map(|()| ScriptedLink(Arc::clone(&self.0)))
    }

    async fn registry(&self, _session_id: SessionId) -> Standing {
        self.0.pause(Stage::Registry);
        self.0
            .registry
            .lock()
            .expect("the script")
            .pop_front()
            .unwrap_or(Standing::Lives)
    }
}

/// A quick pace: each stage at most 60 ms, a rest of 2 ms.
const QUICK: Pace = Pace {
    stage: Duration::from_millis(60),
    poll: Duration::from_millis(2),
};

/// The longest a case may take: every case ends well within it, and one that does not is a fault.
const CASE_BOUND: Duration = Duration::from_secs(10);

fn running(serial: u64) -> Reply {
    Reply::Answer(SessionCommandResultResult::of(
        CommandResultState::Running,
        serial,
    ))
}

fn none_yet(serial: u64) -> Reply {
    Reply::Answer(SessionCommandResultResult::of(
        CommandResultState::NoneYet,
        serial,
    ))
}

fn only(state: CommandResultState) -> Reply {
    Reply::Answer(SessionCommandResultResult::only(state))
}

fn ended_answer(serial: u64, status: u64) -> SessionCommandResultResult {
    SessionCommandResultResult {
        state: CommandResultState::Ended,
        serial: Nullable::some(U64::new(serial)),
        exit_status: Nullable::some(U64::new(status)),
        duration_ms: Nullable::some(DurationMs::new(4_200)),
        started_at_ms: Nullable::some(TimestampMs::new(1_700_000_000_000)),
        ended_at_ms: Nullable::some(TimestampMs::new(1_700_000_004_200)),
    }
}

fn ended(serial: u64, status: u64) -> Reply {
    Reply::Answer(ended_answer(serial, status))
}

fn scripted(replies: Vec<Reply>) -> (Door, Arc<Script>) {
    let script = Arc::new(Script {
        replies: Mutex::new(replies.into()),
        ..Script::default()
    });
    (Door(Arc::clone(&script)), script)
}

/// Runs a wait of `time` on the real clock, bounded by [`CASE_BOUND`].
async fn waited(door: &Door, time: Duration) -> Result<Outcome> {
    let clock = SystemContinuousClock::new();
    let deadline = Deadline::start(&clock, time);
    tokio::time::timeout(CASE_BOUND, drive(door, &deadline, QUICK))
        .await
        .expect("the wait ends within the case's bound")
}

fn serials(script: &Script) -> Vec<Option<u64>> {
    script
        .asked
        .lock()
        .expect("the script")
        .iter()
        .map(|params| params.serial.0.map(U64::get))
        .collect()
}

#[test]
fn a_time_is_a_whole_number_of_seconds_minutes_or_hours_from_one_second_to_a_day() {
    for (text, seconds) in [("1s", 1), ("90s", 90), ("10m", 600), ("24h", 86_400)] {
        assert_eq!(
            parse_timeout(text).expect("a time"),
            Duration::from_secs(seconds),
            "{text}"
        );
    }
    for text in [
        "",
        "s",
        "10",
        "0s",
        "25h",
        "1441m",
        "1.5m",
        "-1s",
        "+1s",
        "1d",
        " 5s",
        "5 s",
        "5ms",
        "99999999999999999999h",
    ] {
        assert!(
            matches!(parse_timeout(text), Err(CliError::Usage(_))),
            "{text:?} is refused"
        );
    }
}

#[tokio::test]
async fn a_wait_bound_to_a_running_command_ends_with_its_status_and_asks_for_that_serial_alone() {
    let (door, script) = scripted(vec![running(7), running(7), ended(7, 3)]);
    let outcome = waited(&door, Duration::from_secs(5)).await.expect("ends");
    assert_eq!(
        outcome,
        Outcome::Ended(Ended {
            exit_status: 3,
            duration_ms: 4_200,
            started_at_ms: 1_700_000_000_000,
            ended_at_ms: 1_700_000_004_200,
        })
    );
    assert_eq!(serials(&script), [None, Some(7), Some(7)]);
    assert_eq!(
        script.opened.load(Ordering::SeqCst),
        1,
        "one connection serves every question"
    );
}

#[tokio::test]
async fn a_wait_at_rest_is_bound_to_the_next_command_and_ignores_the_one_before() {
    let (door, script) = scripted(vec![none_yet(5), none_yet(5), running(5), ended(5, 0)]);
    let outcome = waited(&door, Duration::from_secs(5)).await.expect("ends");
    assert!(matches!(
        outcome,
        Outcome::Ended(Ended { exit_status: 0, .. })
    ));
    assert_eq!(serials(&script), [None, Some(5), Some(5), Some(5)]);
}

#[tokio::test]
async fn an_answer_about_another_serial_is_not_taken_for_the_bound_command() {
    for reply in [running(8), ended(8, 0), none_yet(8)] {
        let (door, _) = scripted(vec![running(7), reply]);
        assert_eq!(
            waited(&door, Duration::from_secs(5)).await.ok(),
            Some(Outcome::NoEnd(NoEnd::NotAvailable)),
            "an answer about another serial is no answer about the bound command"
        );
    }
}

#[tokio::test]
async fn an_ended_answer_that_lacks_a_member_is_not_taken_for_an_end() {
    let mut partial = ended_answer(7, 0);
    partial.ended_at_ms = Nullable::null();
    let (door, _) = scripted(vec![running(7), Reply::Answer(partial)]);
    assert_eq!(
        waited(&door, Duration::from_secs(5)).await.expect("ends"),
        Outcome::NoEnd(NoEnd::NotAvailable)
    );
}

#[tokio::test]
async fn a_lost_first_answer_is_asked_again_with_the_same_wait_and_binds_nothing_new() {
    let (door, script) = scripted(vec![Reply::Lost, running(2), ended(2, 9)]);
    let outcome = waited(&door, Duration::from_secs(5)).await.expect("ends");
    assert!(matches!(
        outcome,
        Outcome::Ended(Ended { exit_status: 9, .. })
    ));
    assert_eq!(
        serials(&script),
        [None, None, Some(2)],
        "the repeat of the binding question is still the binding question"
    );
    let asked = script.asked.lock().expect("the script");
    assert!(
        asked
            .iter()
            .all(|params| params.wait_id == asked[0].wait_id),
        "every question of one wait carries the wait's own identifier"
    );
    assert_eq!(
        script.opened.load(Ordering::SeqCst),
        2,
        "the lost link was closed and a new one made"
    );
}

#[tokio::test]
async fn an_end_that_answers_the_repeated_binding_question_after_a_lost_answer_is_taken() {
    let (door, script) = scripted(vec![Reply::Lost, ended(2, 9)]);
    let outcome = waited(&door, Duration::from_secs(5)).await.expect("ends");
    assert_eq!(
        outcome,
        Outcome::Ended(Ended {
            exit_status: 9,
            duration_ms: 4_200,
            started_at_ms: 1_700_000_000_000,
            ended_at_ms: 1_700_000_004_200,
        }),
        "the command ended while the first answer was lost: the worker gives that binding's end"
    );
    assert_eq!(
        serials(&script),
        [None, None],
        "the repeat is still the binding question"
    );
}

#[tokio::test]
async fn a_busy_answer_is_asked_again_and_a_closed_one_ends_the_wait() {
    let (door, _) = scripted(vec![
        only(CommandResultState::Busy),
        running(1),
        only(CommandResultState::Busy),
        only(CommandResultState::Closed),
    ]);
    assert_eq!(
        waited(&door, Duration::from_secs(5)).await.expect("ends"),
        Outcome::NoEnd(NoEnd::Closed)
    );
}

#[tokio::test]
async fn gone_and_no_integration_end_the_wait_with_their_own_outcomes() {
    for (state, outcome) in [
        (CommandResultState::Gone, NoEnd::NotAvailable),
        (CommandResultState::NoIntegration, NoEnd::NoShellIntegration),
        (CommandResultState::Closed, NoEnd::Closed),
    ] {
        let (door, _) = scripted(vec![running(1), only(state)]);
        assert_eq!(
            waited(&door, Duration::from_secs(5)).await.expect("ends"),
            Outcome::NoEnd(outcome),
            "{state:?}"
        );
    }
}

#[tokio::test]
async fn a_link_that_breaks_while_the_registry_says_the_session_closed_ends_the_wait_closed() {
    let (door, script) = scripted(vec![running(1), Reply::Lost]);
    script
        .registry
        .lock()
        .expect("the script")
        .push_back(Standing::Closed);
    assert_eq!(
        waited(&door, Duration::from_secs(5)).await.expect("ends"),
        Outcome::NoEnd(NoEnd::Closed)
    );
}

#[tokio::test]
async fn a_session_the_registry_never_held_is_not_available() {
    let (door, script) = scripted(vec![running(1), Reply::Lost]);
    script
        .registry
        .lock()
        .expect("the script")
        .push_back(Standing::Unknown);
    assert_eq!(
        waited(&door, Duration::from_secs(5)).await.expect("ends"),
        Outcome::NoEnd(NoEnd::NotAvailable)
    );
}

#[tokio::test]
async fn a_wait_goes_on_through_a_restart_of_the_daemon_while_the_registry_says_the_session_lives()
{
    let (door, script) = scripted(vec![running(1), Reply::Lost, running(1), ended(1, 0)]);
    {
        let mut registry = script.registry.lock().expect("the script");
        registry.push_back(Standing::Unreached);
        registry.push_back(Standing::Lives);
    }
    let outcome = waited(&door, Duration::from_secs(5)).await.expect("ends");
    assert!(matches!(
        outcome,
        Outcome::Ended(Ended { exit_status: 0, .. })
    ));
    assert_eq!(serials(&script), [None, Some(1), Some(1), Some(1)]);
}

#[tokio::test]
async fn a_session_with_no_worker_yet_is_waited_for() {
    let (door, script) = scripted(vec![none_yet(1), ended(1, 0)]);
    {
        let mut locates = script.locates.lock().expect("the script");
        locates.push_back(Located::Starting);
        locates.push_back(Located::Starting);
    }
    let outcome = waited(&door, Duration::from_secs(5)).await.expect("ends");
    assert!(matches!(outcome, Outcome::Ended(_)));
}

#[tokio::test]
async fn a_session_that_closed_before_the_wait_began_is_found_closed() {
    let (door, script) = scripted(vec![]);
    script
        .locates
        .lock()
        .expect("the script")
        .push_back(Located::Closed);
    assert_eq!(
        waited(&door, Duration::from_secs(5)).await.expect("ends"),
        Outcome::NoEnd(NoEnd::Closed)
    );
    assert_eq!(
        script.opened.load(Ordering::SeqCst),
        0,
        "no worker was asked"
    );
}

#[tokio::test]
async fn a_worker_that_never_answers_ends_the_wait_by_the_deadline_with_the_host_not_reached() {
    // Each question is held for far longer than the wait's time, and then the link breaks: a
    // question with no bound of its own would hold the wait for all of that time and be asked once.
    let (door, script) = scripted(vec![
        Reply::Held(Duration::from_secs(2)),
        Reply::Held(Duration::from_secs(2)),
    ]);
    let started = std::time::Instant::now();
    let ended = waited(&door, Duration::from_millis(250)).await;
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(1),
        "the wait ended by its deadline of 250 ms and not when the first question's two seconds \
         were over: {took:?}"
    );
    let error = ended.expect_err("no answer is no end");
    assert_eq!(error.exit_code(), 3);
    assert!(
        script.asked.lock().expect("the script").len() >= 2,
        "each silent question was ended by its own bound and asked again"
    );
    assert!(
        script.opened.load(Ordering::SeqCst) >= 2,
        "a connection that did not answer is closed and never used again"
    );
}

#[tokio::test(start_paused = true)]
async fn a_silent_first_question_reports_a_close_only_before_the_total_deadline() {
    // The registry knows the session closed. Only a wait with time left
    // after the first question's ten seconds can ask it.
    for (spent, advance, word, line, code) in [
        (0, 10, "closed", "session closed", 13),
        (11, 1, "timed_out", "time ran out", 15),
    ] {
        let (door, script) = scripted(vec![Reply::Silence]);
        script
            .registry
            .lock()
            .expect("the script")
            .push_back(Standing::Closed);
        let deadline = Deadline::start(&script.clock, Duration::from_secs(12));
        script.clock.advance(Duration::from_secs(spent));

        // Check at the start and just before the earlier limit. Move the
        // continuous clock and Tokio's paused timers together.
        let mut wait = std::pin::pin!(drive(&door, &deadline, Pace::LIVE));
        let margin = Duration::from_millis(50);
        for elapsed in [Duration::from_secs(advance) - margin, margin] {
            let poll =
                std::future::poll_fn(|cx| std::task::Poll::Ready(wait.as_mut().poll(cx))).await;
            assert!(poll.is_pending());
            assert_eq!(serials(&script), [None]);
            script.clock.advance(elapsed);
            tokio::time::advance(elapsed).await;
        }
        let outcome = tokio::time::timeout(margin, wait)
            .await
            .expect("the first limit ends the wait")
            .expect("the worker was reached");
        assert_eq!(serials(&script), [None]);
        assert_eq!(
            script.registry.lock().expect("the script").is_empty(),
            word == "closed"
        );
        assert_eq!(outcome.line().as_str(), line);
        assert_eq!(
            outcome.document().json(),
            serde_json::json!({
                "outcome": word,
                "exit_status": null,
                "duration_ms": null,
                "started_at_ms": null,
                "ended_at_ms": null,
            })
        );
        let Completion::Reported(error) = finish(outcome, true).expect("report the result") else {
            panic!("a wait without a status must report its own exit code");
        };
        assert_eq!(error.exit_code(), code);
    }
}

#[tokio::test]
async fn a_command_that_does_not_end_gives_the_time_ran_out() {
    let (door, _) = scripted((0..400).map(|_| running(1)).collect());
    assert_eq!(
        waited(&door, Duration::from_millis(150))
            .await
            .expect("ends"),
        Outcome::NoEnd(NoEnd::TimedOut)
    );
}

#[tokio::test]
async fn a_door_that_never_locates_the_target_ends_by_the_deadline() {
    struct Hung;
    impl super::Door for Hung {
        type Link = ScriptedLink;
        async fn locate(&self) -> Result<Located> {
            std::future::pending().await
        }
        async fn open(&self, _: SessionId) -> std::result::Result<ScriptedLink, Unopened> {
            Err(Unopened::Unreached)
        }
        async fn registry(&self, _: SessionId) -> Standing {
            std::future::pending().await
        }
    }
    let clock = SystemContinuousClock::new();
    let deadline = Deadline::start(&clock, Duration::from_millis(200));
    let error = tokio::time::timeout(CASE_BOUND, drive(&Hung, &deadline, QUICK))
        .await
        .expect("the wait ends within the case's bound")
        .expect_err("a target that cannot be found is no end");
    assert_eq!(error.exit_code(), 3);
}

#[tokio::test]
async fn a_registry_that_never_answers_does_not_hold_the_wait_past_its_bound() {
    struct Mute(Arc<Script>);
    impl super::Door for Mute {
        type Link = ScriptedLink;
        async fn locate(&self) -> Result<Located> {
            Ok(Located::Live(session()))
        }
        async fn open(&self, _: SessionId) -> std::result::Result<ScriptedLink, Unopened> {
            Ok(ScriptedLink(Arc::clone(&self.0)))
        }
        async fn registry(&self, _: SessionId) -> Standing {
            std::future::pending().await
        }
    }
    let script = Arc::new(Script {
        replies: Mutex::new(VecDeque::from([Reply::Lost, Reply::Lost, Reply::Lost])),
        ..Script::default()
    });
    let clock = SystemContinuousClock::new();
    let deadline = Deadline::start(&clock, Duration::from_millis(300));
    let error = tokio::time::timeout(CASE_BOUND, drive(&Mute(script), &deadline, QUICK))
        .await
        .expect("the wait ends within the case's bound")
        .expect_err("a host that does not answer is not reached");
    assert_eq!(error.exit_code(), 3);
}

#[tokio::test]
async fn an_answer_that_arrives_after_the_time_is_up_is_not_taken() {
    let (door, script) = scripted(vec![running(1)]);
    script
        .replies
        .lock()
        .expect("the script")
        .push_back(Reply::After(Duration::from_secs(30), ended_answer(1, 0)));
    let clock = script.clock.clone();
    let deadline = Deadline::start(&clock, Duration::from_secs(20));
    let outcome = tokio::time::timeout(CASE_BOUND, drive(&door, &deadline, QUICK))
        .await
        .expect("the wait ends within the case's bound")
        .expect("ends");
    assert_eq!(
        outcome,
        Outcome::NoEnd(NoEnd::TimedOut),
        "a pause past the deadline does not turn an end into an answer"
    );
}

/// Runs a wait of 20 s on a clock moved by hand, whose door takes 30 s to give the reply of `stage`.
async fn waited_with_a_late(stage: Stage, door: &Door, script: &Script) -> Result<Outcome> {
    *script.late.lock().expect("the script") = Some(stage);
    let clock = script.clock.clone();
    let deadline = Deadline::start(&clock, Duration::from_secs(20));
    tokio::time::timeout(CASE_BOUND, drive(door, &deadline, QUICK))
        .await
        .expect("the wait ends within the case's bound")
}

#[tokio::test]
async fn a_target_found_after_the_time_is_up_is_not_taken() {
    let (door, script) = scripted(vec![]);
    script
        .locates
        .lock()
        .expect("the script")
        .push_back(Located::Closed);
    let outcome = waited_with_a_late(Stage::Locate, &door, &script)
        .await
        .expect("ends");
    assert_eq!(
        outcome,
        Outcome::NoEnd(NoEnd::TimedOut),
        "a pause past the deadline does not turn a closed session into an answer"
    );
    assert_eq!(
        script.opened.load(Ordering::SeqCst),
        0,
        "no worker was asked"
    );
}

#[tokio::test]
async fn a_connection_made_after_the_time_is_up_starts_no_question() {
    let (door, script) = scripted(vec![running(1)]);
    let outcome = waited_with_a_late(Stage::Open, &door, &script)
        .await
        .expect("ends");
    assert_eq!(outcome, Outcome::NoEnd(NoEnd::TimedOut));
    assert!(
        script.asked.lock().expect("the script").is_empty(),
        "a connection that was made after the deadline carried no question"
    );
}

#[tokio::test]
async fn a_registry_that_answers_after_the_time_is_up_is_not_taken() {
    let (door, script) = scripted(vec![Reply::Lost]);
    script
        .registry
        .lock()
        .expect("the script")
        .push_back(Standing::Closed);
    let error = waited_with_a_late(Stage::Registry, &door, &script)
        .await
        .expect_err("a late answer of the registry is not an end");
    assert_eq!(error.exit_code(), 3, "the host was not reached in time");
}

#[tokio::test]
async fn an_environment_stage_that_fails_after_the_time_is_up_gives_the_time_running_out() {
    // The caller's environment is found late, and the stage fails: the time ran out, and the second
    // stage never starts.
    let clock = ManualClock::new();
    let deadline = Deadline::start(&clock, Duration::from_secs(20));
    let found = found_environment(
        &deadline,
        async {
            clock.advance(Duration::from_secs(30));
            Err(host_not_reached())
        },
        |_| unreachable!("the second stage starts after the time is up"),
    )
    .await;
    assert!(
        matches!(found, Ok(None)),
        "the wait timed out before the caller's environment lookup failed"
    );

    // The environment the caller names is looked up late, and it is not known: the same.
    let clock = ManualClock::new();
    let deadline = Deadline::start(&clock, Duration::from_secs(20));
    let found = found_environment(&deadline, async { Ok((environment(1), None)) }, |_| {
        clock.advance(Duration::from_secs(30));
        Err(Real::unknown())
    })
    .await;
    assert!(
        matches!(found, Ok(None)),
        "the wait timed out before the named environment lookup failed"
    );

    // In time, the same failure is the host not reached.
    let clock = ManualClock::new();
    let deadline = Deadline::start(&clock, Duration::from_secs(20));
    let error = found_environment(&deadline, async { Err(host_not_reached()) }, |_| {
        unreachable!("the second stage starts after the first failed")
    })
    .await
    .expect_err("a failure in time is the wait's failure");
    assert_eq!(error.exit_code(), 3);
}

#[tokio::test]
async fn a_right_withdrawn_between_two_questions_ends_the_wait_with_the_hosts_refusal() {
    let (door, _) = scripted(vec![
        running(1),
        Reply::Refused(ErrorCode::PermissionDenied),
    ]);
    let error = waited(&door, Duration::from_secs(5))
        .await
        .expect_err("the refusal ends the wait");
    assert_eq!(error.exit_code(), 8);
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn a_worker_that_replaced_the_bound_one_is_not_asked() {
    let (door, script) = scripted(vec![]);
    script
        .opens
        .lock()
        .expect("the script")
        .push_back(Err(Unopened::Replaced));
    assert_eq!(
        waited(&door, Duration::from_secs(5)).await.ok(),
        Some(Outcome::NoEnd(NoEnd::NotAvailable)),
        "a worker that replaced the bound one ends the wait and is not followed"
    );
    assert!(script.asked.lock().expect("the script").is_empty());
}

#[tokio::test]
async fn an_older_worker_is_not_asked_and_the_person_is_told_to_start_a_new_session() {
    let (door, script) = scripted(vec![]);
    script
        .opens
        .lock()
        .expect("the script")
        .push_back(Err(Unopened::Older));
    let error = waited(&door, Duration::from_secs(5))
        .await
        .expect_err("an older worker is refused");
    assert_eq!(error.exit_code(), 8);
    assert_eq!(error.code(), ErrorCode::UnsupportedSchema);
    assert!(
        script.asked.lock().expect("the script").is_empty(),
        "no question was sent"
    );
}

#[test]
fn every_failure_text_is_fixed_and_names_nothing_of_the_target() {
    let said: Vec<String> = [
        host_not_reached(),
        too_old(),
        refused(&ProtocolError::new(
            ErrorCode::PermissionDenied,
            "session 4 of environment 9 holds `make test`",
        )),
    ]
    .iter()
    .map(|error| error.said().to_string())
    .collect();
    assert_eq!(
        said,
        [
            "the host could not be reached",
            "the worker of this session cannot be asked how a command ended; start a new session",
            "the host refused the question",
        ]
    );
}

#[test]
fn each_way_to_end_has_its_own_code_and_the_document_has_five_members_always() {
    let codes: Vec<u8> = [
        NoEnd::NotAvailable,
        NoEnd::Closed,
        NoEnd::NoShellIntegration,
        NoEnd::TimedOut,
    ]
    .iter()
    .map(|why| why.exit_code())
    .collect();
    assert_eq!(codes, [12, 13, 14, 15]);

    let members = |outcome: Outcome| {
        let json = outcome.document().json();
        let object = json.as_object().expect("an object").clone();
        let names: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            names.len(),
            5,
            "{names:?}: every outcome has the same five members"
        );
        object
    };
    let ended = members(Outcome::Ended(Ended {
        exit_status: 7,
        duration_ms: 4_200,
        started_at_ms: 1_700_000_000_000,
        ended_at_ms: 1_700_000_004_200,
    }));
    assert_eq!(ended["outcome"], "ended");
    assert_eq!(ended["exit_status"], 7);
    assert_eq!(ended["ended_at_ms"], 1_700_000_004_200_u64);
    for why in [
        NoEnd::NotAvailable,
        NoEnd::Closed,
        NoEnd::NoShellIntegration,
        NoEnd::TimedOut,
        NoEnd::Interrupted,
    ] {
        let none = members(Outcome::NoEnd(why));
        assert_eq!(none["outcome"], why.word());
        for member in ["exit_status", "duration_ms", "started_at_ms", "ended_at_ms"] {
            assert!(
                none[member].is_null(),
                "{member} is null when nothing ended"
            );
        }
    }
}

#[test]
fn the_line_of_an_end_names_the_status_and_the_time_it_took_and_nothing_else() {
    let line = Outcome::Ended(Ended {
        exit_status: 7,
        duration_ms: 4_250,
        started_at_ms: 1_700_000_000_000,
        ended_at_ms: 1_700_000_004_250,
    })
    .line();
    assert_eq!(line.to_string(), "ended with status 7 after 4.2 s");
}

#[test]
fn a_command_that_succeeds_in_the_same_millisecond_reports_both_zeros() {
    let mut answer = ended_answer(4, 0);
    answer.duration_ms = Nullable::some(DurationMs::new(0));
    answer.ended_at_ms = answer.started_at_ms;
    let Step::Done(outcome) = step(&mut Some(4), &answer) else {
        panic!("the command ended");
    };

    assert_eq!(
        outcome.document().json(),
        serde_json::json!({
            "outcome": "ended",
            "exit_status": 0,
            "duration_ms": 0,
            "started_at_ms": 1_700_000_000_000_u64,
            "ended_at_ms": 1_700_000_000_000_u64,
        })
    );
    assert_eq!(
        outcome.line().to_string(),
        "ended with status 0 after 0.0 s"
    );
}

#[test]
fn the_deadline_is_the_time_left_on_a_clock_moved_by_hand() {
    let clock = ManualClock::new();
    let deadline = Deadline::start(&clock, Duration::from_secs(10));
    assert_eq!(deadline.left(), Duration::from_secs(10));
    assert_eq!(
        deadline.bound(Duration::from_secs(30)),
        Duration::from_secs(10),
        "a stage is never given more than the time left"
    );
    assert_eq!(
        deadline.bound(Duration::from_secs(3)),
        Duration::from_secs(3)
    );
    clock.advance(Duration::from_secs(10));
    assert!(deadline.passed());
    assert_eq!(deadline.left(), Duration::ZERO);
    let _ = clock.now();
}

/// What a wait does when a signal arrives, run as the child of the case that sends the signal: it
/// installs the watchers as `wait_and_report` does, says it is ready, and ends as it ends on a
/// signal.
#[cfg(unix)]
#[test]
#[ignore = "run as the child of the case that signals it"]
fn the_child_that_waits_to_be_signalled() {
    let json = std::env::var_os("KR_WAIT_CHILD_JSON").is_some();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let mut signals = Interrupts::watch();
        // The test harness has written `test <name> ... ` without ending the line: the line break
        // puts the word alone on a line of its own, which the parent case reads. The watchers are
        // installed by now, so the word is said after them and never before.
        println!("\nready");
        let signal = signals.next().await;
        interrupted(signal, json);
    });
}

/// What a wait does when a signal arrives while a stage of it works, run as the child of the case
/// that sends the signal: the wait of `wait_and_report`, whose one stage says it is ready, holds
/// its thread for two seconds, as a blocking call of the host's registry does, and then waits for
/// ever. Nothing ends it but the signal.
#[cfg(unix)]
#[test]
#[ignore = "run as the child of the case that signals it"]
fn the_child_that_is_busy_when_signalled() {
    let json = std::env::var_os("KR_WAIT_CHILD_JSON").is_some();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let _ = until_signalled(json, async {
            println!("\nready");
            std::thread::sleep(Duration::from_secs(2));
            std::future::pending::<Result<Outcome>>().await
        })
        .await;
    });
}

/// A child of a case that signals it: the process, what it said, and the lines it goes on to say.
#[cfg(unix)]
struct WaitingChild {
    child: std::process::Child,
    number: u32,
    heard: std::sync::mpsc::Receiver<String>,
    said: Vec<String>,
}

/// The child that says it is ready and waits to be signalled.
#[cfg(unix)]
const IDLE_CHILD: &str = "wait::tests::the_child_that_waits_to_be_signalled";
/// The child whose stage holds its thread when the signal comes.
#[cfg(unix)]
const BUSY_CHILD: &str = "wait::tests::the_child_that_is_busy_when_signalled";

/// Reads what the child went on to say until it closes its output, for `total` at most.
#[cfg(unix)]
fn drain(heard: &std::sync::mpsc::Receiver<String>, said: &mut Vec<String>, total: Duration) {
    let until = std::time::Instant::now() + total;
    while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
        match heard.recv_timeout(left) {
            Ok(line) => said.push(line),
            Err(_) => break,
        }
    }
}

/// Starts this test program as the case's own child named `child`, and returns once it said it is
/// ready. The child says so after it installed what it watches, so no case waits for that by a
/// sleep. With `hangup_ignored` the child starts with the hang-up ignored, as `nohup` leaves it: the
/// shell sets that disposition and then becomes the program.
#[cfg(unix)]
fn start_waiting_child(child: &str, json: bool, hangup_ignored: bool) -> WaitingChild {
    use std::io::{BufRead as _, BufReader};
    use std::process::Stdio;

    let program = std::env::current_exe().expect("this test program");
    let mut command = if hangup_ignored {
        let mut shell = std::process::Command::new("/bin/sh");
        shell
            .args(["-c", "trap '' HUP; exec \"$0\" \"$@\""])
            .arg(&program);
        shell
    } else {
        std::process::Command::new(&program)
    };
    command
        .args([
            "--ignored",
            "--exact",
            child,
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // The three signals the wait catches start at their default, whatever this test program
    // inherited: a job run under `nohup` leaves the hang-up ignored, and a wait that starts with a
    // signal ignored leaves it so, as the case after this one needs.
    #[expect(
        unsafe_code,
        reason = "setting a signal's disposition in a new process has no safe form in the standard \
                  library"
    )]
    // SAFETY: the closure runs in the child between its start and the new program, and calls only
    // `signal`, which is async-signal-safe, with dispositions and not handler functions.
    unsafe {
        use std::os::unix::process::CommandExt as _;

        command.pre_exec(|| {
            for signal in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
                libc::signal(signal, libc::SIG_DFL);
            }
            Ok(())
        });
    }
    if json {
        command.env("KR_WAIT_CHILD_JSON", "1");
    }
    let mut child = command.spawn().expect("starts its own child");
    let number = child.id();
    let stdout = child.stdout.take().expect("a piped standard output");
    let (lines, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let mut said = Vec::new();
    // One bound for the whole start, not one for each line the child says.
    let until = std::time::Instant::now() + Duration::from_secs(30);
    let ready = loop {
        let left = until.saturating_duration_since(std::time::Instant::now());
        match heard.recv_timeout(left) {
            Ok(line) if line == "ready" => break true,
            Ok(line) => said.push(line),
            Err(_) => break false,
        }
    };
    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        panic!("the child was not ready: {said:?}");
    }
    WaitingChild {
        child,
        number,
        heard,
        said,
    }
}

/// Sends the signal `name` to the child with process number `number`, which this case's own start
/// returned, and to no other process.
#[cfg(unix)]
fn send_signal(number: u32, name: &str) {
    let sent = std::process::Command::new("/bin/kill")
        .args(["-s", name, &number.to_string()])
        .status()
        .expect("runs kill");
    assert!(sent.success(), "the signal was sent to the child");
}

/// Waits for the child to end, for 30 seconds at most, and gives how it ended.
#[cfg(unix)]
fn end_of(child: &mut std::process::Child) -> std::process::ExitStatus {
    let started = std::time::Instant::now();
    loop {
        match child.try_wait().expect("reads the child") {
            Some(status) => return status,
            None if started.elapsed() > Duration::from_secs(30) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the child did not end after the signal");
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// An interrupt, a hang-up and a terminate each end the wait by that signal, after it printed its
/// last line, so a loop that called it stops. The signal goes to this case's own child alone, by the
/// number its start returned.
#[cfg(unix)]
#[test]
fn a_signal_ends_the_wait_by_that_signal_after_the_last_line() {
    use std::os::unix::process::ExitStatusExt as _;

    for (name, signal, json) in [
        ("INT", libc::SIGINT, false),
        ("HUP", libc::SIGHUP, false),
        ("TERM", libc::SIGTERM, false),
        ("TERM", libc::SIGTERM, true),
    ] {
        let mut waiting = start_waiting_child(IDLE_CHILD, json, false);
        send_signal(waiting.number, name);
        let status = end_of(&mut waiting.child);
        let heard = waiting.heard;
        let mut said = waiting.said;
        assert_eq!(
            status.signal(),
            Some(signal),
            "{name}: the wait ended by the signal and not by a code of its own: {status:?}"
        );
        drain(&heard, &mut said, Duration::from_secs(5));
        let all = said.join("\n");
        assert!(
            all.contains("interrupted"),
            "{name}: the last line was printed before the end: {all:?}"
        );
        if json {
            assert!(
                all.contains("\"outcome\": \"interrupted\""),
                "the last line is the document: {all:?}"
            );
        }
    }
}

/// A hang-up that was ignored when the wait started, as `nohup` leaves it, does not end the wait:
/// it is alive a second after it, and a terminate then ends it by that signal after its last line.
/// Both signals go to this case's own child alone, by the number its start returned.
#[cfg(unix)]
#[test]
fn a_hangup_that_was_ignored_at_the_start_does_not_end_the_wait() {
    use std::os::unix::process::ExitStatusExt as _;

    let mut waiting = start_waiting_child(IDLE_CHILD, false, true);
    send_signal(waiting.number, "HUP");
    std::thread::sleep(Duration::from_secs(1));
    let ended = waiting.child.try_wait().expect("reads the child");
    assert!(
        ended.is_none(),
        "the wait goes on after a hang-up that was ignored at its start: {ended:?}"
    );
    send_signal(waiting.number, "TERM");
    let status = end_of(&mut waiting.child);
    assert_eq!(
        status.signal(),
        Some(libc::SIGTERM),
        "a terminate still ends it, by that signal: {status:?}"
    );
    let heard = waiting.heard;
    let mut said = waiting.said;
    drain(&heard, &mut said, Duration::from_secs(5));
    let all = said.join("\n");
    assert!(
        all.contains("interrupted"),
        "the last line was printed before the end: {all:?}"
    );
}

/// A signal that comes while a stage of the wait holds its thread is kept: the watchers are
/// installed before the first stage, so the last line is printed when the stage lets go, and the
/// wait ends by that signal. The signal goes to this case's own child alone.
#[cfg(unix)]
#[test]
fn a_signal_that_comes_while_a_stage_works_prints_the_last_line_when_the_stage_lets_go() {
    use std::os::unix::process::ExitStatusExt as _;

    let mut waiting = start_waiting_child(BUSY_CHILD, false, false);
    send_signal(waiting.number, "TERM");
    let status = end_of(&mut waiting.child);
    assert_eq!(
        status.signal(),
        Some(libc::SIGTERM),
        "the wait ended by the signal: {status:?}"
    );
    let heard = waiting.heard;
    let mut said = waiting.said;
    drain(&heard, &mut said, Duration::from_secs(5));
    let all = said.join("\n");
    assert!(
        all.contains("interrupted"),
        "the last line was printed though the signal came while a stage held its thread: {all:?}"
    );
}

const NO_VARIABLES: &[&str] = &[];
const SESSION_ONLY: &[&str] = &[resolve::SESSION_VARIABLE];
const ATTACHMENT_ONLY: &[&str] = &[resolve::ATTACHMENT_VARIABLE];
const BOTH_VARIABLES: &[&str] = &[resolve::SESSION_VARIABLE, resolve::ATTACHMENT_VARIABLE];

/// The process's variables, as a test sets them: only the named ones are set.
fn set_only(names: &'static [&'static str]) -> impl Fn(&str) -> bool {
    move |name| names.contains(&name)
}

fn environment(byte: u8) -> EnvironmentId {
    EnvironmentId::new(Uuid::from_bytes([byte; 16]))
}

fn another_session() -> SessionId {
    SessionId::new(Uuid::from_bytes([5; 16]))
}

#[test]
fn an_environment_that_cannot_be_read_is_a_host_not_reached_in_fixed_words() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let file = folder.path().join("a-file");
    std::fs::write(&file, b"").expect("a file");
    // A state root below a file can be neither read nor made.
    let paths = HostPaths::new(folder.path().join("runtime"), file.join("state"))
        .expect("the roots resolve");
    for error in [
        own_environment(&paths).expect_err("the own environment cannot be read"),
        bound_environment(&paths, environment(1)).expect_err("the environments cannot be listed"),
    ] {
        assert_eq!(error.said().to_string(), "the host could not be reached");
        assert_eq!(error.exit_code(), 3);
    }
}

#[test]
fn a_caller_outside_every_session_is_allowed() {
    let caller = caller_standing(Membership::Outside, set_only(NO_VARIABLES));
    assert_eq!(
        caller.ok(),
        Some(Caller::Outside),
        "a plain terminal of the same person may wait"
    );
}

#[test]
fn a_caller_that_a_worker_claims_is_inside_that_session_whatever_the_variables_say() {
    for set in [NO_VARIABLES, SESSION_ONLY, BOTH_VARIABLES] {
        let caller = caller_standing(Membership::Inside(session()), set_only(set))
            .expect("a claimed process is inside its session");
        assert_eq!(caller, Caller::Inside(session()), "{set:?}");
    }
}

#[test]
fn a_session_variable_set_with_no_worker_claiming_the_process_refuses_the_wait() {
    for set in [SESSION_ONLY, ATTACHMENT_ONLY, BOTH_VARIABLES] {
        let error = caller_standing(Membership::Outside, set_only(set))
            .expect_err("no worker claims a process that the variables place in a session");
        assert_eq!(error.exit_code(), 3, "{set:?}");
        assert_eq!(error.said().to_string(), "the host could not be reached");
    }
}

#[test]
fn a_claim_that_could_not_be_established_refuses_the_wait_in_fixed_words() {
    for membership in [
        Membership::Unknown(Shown::said("session 4 of environment 9 did not say")),
        Membership::Unreadable(Shown::said("the records of environment 9 cannot be read")),
    ] {
        let error = caller_standing(membership, set_only(NO_VARIABLES))
            .expect_err("a caller that cannot be placed does not wait");
        assert_eq!(error.exit_code(), 3);
        assert_eq!(error.said().to_string(), "the host could not be reached");
    }
}

#[test]
fn a_session_cannot_wait_for_a_command_of_its_own() {
    let bound = environment(1);
    let error = target_allowed(bound, Some(session()), (bound, session()))
        .expect_err("a session does not wait for itself");
    assert_eq!(error.exit_code(), 2);
    assert_eq!(
        error.said().to_string(),
        "a session cannot wait for a command of its own"
    );
    target_allowed(bound, Some(session()), (bound, another_session()))
        .expect("another session of the environment may be waited for");
    target_allowed(bound, None, (bound, session()))
        .expect("a caller outside every session has no session of its own");
}

#[test]
fn a_session_of_another_environment_is_unknown_even_when_it_is_the_callers_own() {
    let bound = environment(1);
    let unknown = Real::unknown();
    for own in [Some(session()), None] {
        let error = target_allowed(bound, own, (environment(2), session()))
            .expect_err("a session of another environment does not exist here");
        assert_eq!(error.exit_code(), unknown.exit_code(), "{own:?}");
        assert_eq!(error.said().to_string(), unknown.said().to_string());
    }
}

/// Publishes the descriptor of session `byte`, numbered `display`, in `environment`.
fn published_for(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
    byte: u8,
    display: u64,
) -> SessionId {
    let session_id = SessionId::new(Uuid::from_bytes([byte; 16]));
    let descriptor = WorkerDescriptor {
        session_id,
        session_epoch: kr_protocol::ids::SessionEpoch::V1,
        environment_id,
        display_number: kr_protocol::session::DisplayNumber::new(display),
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        process_start_identity: kr_ipc::identity::current_process_start_identity()
            .expect("a process identity"),
        protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
        endpoint: environment
            .worker_endpoint(kr_protocol::session::DisplayNumber::new(display))
            .expect("an endpoint")
            .as_text(),
        worker_public_key: *kr_crypto::keys::AuthorisationKeyPair::generate()
            .expect("a key pair")
            .public(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        published_at_ms: TimestampMs::new(0),
    };
    kr_ipc::descriptor::publish(environment, &descriptor).expect("publishes");
    session_id
}

/// The real door, on a host tree of the case's own with two environments and no daemon: it
/// looks for the target in the bound environment alone, and refuses the caller's own session.
#[tokio::test(flavor = "multi_thread")]
async fn the_real_door_looks_for_the_target_in_the_bound_environment_alone() {
    use super::Door as _;

    let host = kr_ipc::testing::TempHost::create();
    let first = host.environment_id();
    let second = EnvironmentId::new(kr_ipc::new_uuid());
    host.paths()
        .environment(second)
        .create()
        .expect("a second environment on this host");
    let in_first = published_for(&host.environment(), first, 0x11, 1);
    published_for(&host.paths().environment(second), second, 0x22, 1);
    published_for(&host.paths().environment(second), second, 0x33, 2);
    let door = |display: u64, own: Option<SessionId>| Real {
        paths: host.paths(),
        build_id: crate::build_id(),
        environment: KnownEnvironment {
            environment_id: first,
            paths: host.environment(),
        },
        selector: SessionSelector::Display(display),
        own,
        bound: std::sync::Mutex::new(None),
    };
    let patience = Duration::from_secs(30);

    // A number that both environments use names the bound environment's session, and is not
    // ambiguous.
    let near = door(1, None);
    let located = tokio::time::timeout(patience, near.locate())
        .await
        .expect("the lookup ends");
    let Ok(Located::Live(found)) = located else {
        panic!("the session of the bound environment is found");
    };
    assert_eq!(found, in_first);

    // A number that only the other environment uses is not found, and its worker is not taken.
    let far = door(2, None);
    let located = tokio::time::timeout(patience, far.locate())
        .await
        .expect("the lookup ends");
    assert!(
        !matches!(located, Ok(Located::Live(_))),
        "a session of another environment is not the target"
    );
    assert!(
        far.bound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none(),
        "no worker of another environment is bound"
    );

    // The caller's own session is refused, with its own words.
    let own = door(1, Some(in_first));
    let located = tokio::time::timeout(patience, own.locate())
        .await
        .expect("the lookup ends");
    let Err(error) = located else {
        panic!("a session does not wait for its own command");
    };
    assert_eq!(error.exit_code(), 2);
}
