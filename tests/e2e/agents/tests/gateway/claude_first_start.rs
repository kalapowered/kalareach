//! The first start of Claude Code through the host, in the run's new folder: the program typed at
//! the managed shell once, the trust question answered for that folder, and the screen that follows
//! it read and kept, with nothing typed at it.
//!
//! The leg types from what the screen shows and from nothing else. It presses the key that
//! confirms only where the marker is on the answer that trusts the folder, and it types no key at
//! the screen after that. Its record holds every key it typed with the screen before and after the
//! key, and the screen it ended on.

use super::*;

/// The marker the row of the chosen answer starts with.
const MARKER: char = '❯';

/// The program built here that is placed as `claude` where a case starts the stand-in.
const PROGRAM: &str = "claude-first-screens";

/// What the leg waits for, and for how long.
#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds {
    /// The most the trust question takes to show, and the most a key takes to move the marker.
    pub(super) screen: Duration,
    /// The most the screen after the answer takes to become stable.
    pub(super) stable: Duration,
    /// The time between two reads of the screen while it is waited for: the screen is stable
    /// after three reads that show the same rows.
    pub(super) between: Duration,
}

impl Bounds {
    /// The bounds of a start of the stand-in, which answers at once.
    const STAND_IN: Self = Self {
        screen: Duration::from_secs(5),
        stable: Duration::from_secs(8),
        between: Duration::from_secs(1),
    };
}

/// What the entry gives the leg to read and to type at the trust question.
#[derive(Clone, Debug)]
pub(super) struct Trust {
    /// Text that the trust question shows.
    pub(super) question: String,
    /// The key that moves the marker down.
    pub(super) down: String,
    /// The row that holds the marker where it is on the answer that trusts the folder.
    pub(super) answer: String,
    /// The key that confirms the answer under the marker.
    pub(super) confirm: String,
    /// Texts that a screen shows where the agent is not signed in.
    pub(super) signed_out: Vec<String>,
}

impl Trust {
    /// The words of the entry in the build list, which the stand-in's trust question carries too.
    fn stand_in() -> Self {
        Self {
            question: "Quick safety check".to_owned(),
            down: "\u{1b}[B".to_owned(),
            answer: format!("{MARKER} Yes, I trust this folder"),
            confirm: "\r".to_owned(),
            signed_out: vec!["Select login method".to_owned()],
        }
    }

    /// Whether the row that holds the marker is the row of the answer that trusts the folder.
    fn marks_the_answer(&self, rows: &[String]) -> bool {
        rows.iter()
            .map(|row| row.trim_matches(|each: char| each.is_whitespace() || "│┃║".contains(each)))
            .find(|row| row.starts_with(MARKER))
            .is_some_and(|row| row == self.answer)
    }
}

/// Why the leg stopped, with the screen it stopped at.
#[derive(Debug)]
pub(super) struct Stop {
    /// The class of the stop.
    pub(super) class: &'static str,
    why: String,
    rows: Vec<String>,
}

impl Stop {
    /// The stop as a failure says it.
    pub(super) fn text(&self) -> String {
        format!(
            "{}: {}; the screen is:\n{}",
            self.class,
            self.why,
            self.rows.join("\n")
        )
    }
}

/// The screen the leg ended on.
struct Stable {
    rows: Vec<String>,
    reads: u32,
    seconds: f64,
}

/// The rows of a screen without the blanks that end each row and the empty rows that end the
/// screen.
fn trimmed(mut rows: Vec<String>) -> Vec<String> {
    for row in &mut rows {
        row.truncate(row.trim_end().len());
    }
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

/// One start of the program at a terminal, and what it typed.
pub(super) struct Leg<'a> {
    person: &'a Person,
    trust: &'a Trust,
    bounds: Bounds,
    typed: Vec<serde_json::Value>,
}

impl<'a> Leg<'a> {
    pub(super) fn new(person: &'a Person, trust: &'a Trust, bounds: Bounds) -> Self {
        Self {
            person,
            trust,
            bounds,
            typed: Vec::new(),
        }
    }

    fn rows(&self) -> Vec<String> {
        trimmed(self.person.window.screen())
    }

    fn stops(&self, class: &'static str, why: impl Into<String>) -> Stop {
        Stop {
            class,
            why: why.into(),
            rows: self.rows(),
        }
    }

    /// Waits at most `within` for a screen that `done` accepts, and returns it.
    fn waits_for(&self, within: Duration, done: impl Fn(&[String]) -> bool) -> Option<Vec<String>> {
        let started = Instant::now();
        loop {
            let rows = self.rows();
            if done(&rows) {
                return Some(rows);
            }
            if started.elapsed() >= within {
                return None;
            }
            std::thread::sleep(self.bounds.between.min(Duration::from_millis(200)));
        }
    }

    /// Types `bytes`, which the record keeps as `what` with the screen before and the screen after:
    /// the one a moment later, or the first that differs from the one before.
    fn types(&mut self, what: &'static str, bytes: &[u8]) {
        let before = self.rows();
        self.person.window.type_text(bytes);
        let after = self
            .waits_for(self.bounds.between * 3, |rows| rows != before.as_slice())
            .unwrap_or_else(|| self.rows());
        self.typed.push(serde_json::json!({
            "what": what,
            "bytes": bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
            "before": before,
            "after": after,
        }));
    }

    /// Types the line that starts the program, once: the start is the one the record is of.
    pub(super) fn types_the_command(&mut self, line: &str, before_typing: &dyn Fn()) {
        before_typing();
        self.types(
            "the line that starts the program",
            format!("{line}\r").as_bytes(),
        );
    }

    /// Waits for the trust question and answers it for the folder: the key that moves the marker
    /// down only where the marker is not on the answer that trusts the folder, and the key that
    /// confirms only where it is.
    ///
    /// # Errors
    ///
    /// Stops where the question does not show in time, where the agent is not signed in, or where
    /// the marker is not on the answer that trusts the folder, after the key that moves it down: no
    /// key that confirms has been typed.
    pub(super) fn answers_the_trust_question(&mut self) -> Result<(), Stop> {
        let Some(rows) = self.waits_for(self.bounds.screen, |rows| {
            screen_shows(rows, &self.trust.question)
        }) else {
            return Err(self.stops(
                "trust_question_not_shown",
                format!(
                    "the screen shows no {:?} within {:?}",
                    self.trust.question, self.bounds.screen
                ),
            ));
        };
        let down = self.trust.down.clone();
        let confirm = self.trust.confirm.clone();
        if !self.trust.marks_the_answer(&rows) {
            self.types("the key that moves the marker down", down.as_bytes());
            if self
                .waits_for(self.bounds.screen, |rows| self.trust.marks_the_answer(rows))
                .is_none()
            {
                return Err(self.stops(
                    "marker_not_on_the_answer",
                    format!(
                        "the marker is not on {:?} within {:?} of the key that moves it down, \
                         and the key that confirms was not typed",
                        self.trust.answer, self.bounds.screen
                    ),
                ));
            }
        }
        self.types("the key that confirms the answer", confirm.as_bytes());
        Ok(())
    }

    /// Waits for the screen after the answer: one that is no longer the trust question, shows no
    /// text of a start with no sign-in, and shows the same rows (the text, not the cursor) at
    /// three reads in a row.
    ///
    /// # Errors
    ///
    /// Stops where the agent shows it is not signed in, or where no stable screen shows in time.
    fn waits_for_the_stable_screen(&self) -> Result<Stable, Stop> {
        let started = Instant::now();
        let mut last: Option<Vec<String>> = None;
        let (mut same, mut reads) = (0_u32, 0_u32);
        loop {
            let rows = self.rows();
            reads += 1;
            if let Some(text) = self
                .trust
                .signed_out
                .iter()
                .find(|text| screen_shows(&rows, text))
            {
                return Err(Stop {
                    class: "signed_out",
                    why: format!("the screen shows {text:?}"),
                    rows,
                });
            }
            let usable = !rows.is_empty() && !screen_shows(&rows, &self.trust.question);
            same = if usable && last.as_ref() == Some(&rows) {
                same + 1
            } else {
                0
            };
            if same >= 2 {
                return Ok(Stable {
                    rows,
                    reads,
                    seconds: started.elapsed().as_secs_f64(),
                });
            }
            last = Some(rows);
            if started.elapsed() >= self.bounds.stable {
                return Err(self.stops(
                    "no_stable_screen",
                    format!(
                        "no screen shows the same rows at three reads in a row within {:?}",
                        self.bounds.stable
                    ),
                ));
            }
            std::thread::sleep(self.bounds.between);
        }
    }

    /// The record of the start.
    fn record(&self, stable: &Stable) -> serde_json::Value {
        serde_json::json!({
            "typed": self.typed,
            "stable_screen": {
                "rows": stable.rows,
                "reads": stable.reads,
                "seconds": stable.seconds,
            },
        })
    }
}

/// Starts the program in the session's shell, answers the trust question, and returns the record
/// of the screen it waits at.
///
/// # Errors
///
/// Returns the stop, where the start does not reach a stable screen after the answer.
pub(super) fn first_start(
    ctx: &Context,
    session: &Session<'_>,
    trust: &Trust,
    bounds: Bounds,
    line: &str,
) -> Result<serde_json::Value, Stop> {
    let mut leg = Leg::new(&session.person, trust, bounds);
    leg.types_the_command(line, &|| ctx.checks_before_a_typing());
    leg.answers_the_trust_question()?;
    let stable = leg.waits_for_the_stable_screen()?;
    Ok(leg.record(&stable))
}

/// The bytes the stand-in received, in order, as hexadecimal text.
fn received(ctx: &Context) -> String {
    received_lines(ctx).concat()
}

/// Runs `body` over the stand-in's first screens, started with `variants`, on the stand-in route.
fn on_the_stand_in(
    case: &str,
    variants: &str,
    body: impl FnOnce(&Context, Result<serde_json::Value, Stop>) -> serde_json::Value,
) {
    let setup = Setup {
        claude_code: Some(claude_recipe::Program::Built(PROGRAM)),
        no_login: true,
        ..Setup::default()
    };
    run_case_in(
        setup,
        "claude-first-start",
        case,
        "claude_first_start",
        variants,
        |ctx, session| {
            let result = first_start(ctx, session, &Trust::stand_in(), Bounds::STAND_IN, "claude");
            body(ctx, result)
        },
    );
}

/// The rows of the screen the start ended on.
fn stable_rows(record: &serde_json::Value) -> Vec<String> {
    record["stable_screen"]["rows"]
        .as_array()
        .expect("the record holds the stable screen's rows")
        .iter()
        .map(|row| row.as_str().expect("a row of text").to_owned())
        .collect()
}

/// The marker starts on the answer that trusts the folder: the leg types the line, the key that
/// confirms and nothing else, and the screen it ends on is the warning, shown while nothing is
/// typed at it.
#[test]
fn gateway_claude_first_start_types_the_line_and_the_confirming_key_and_nothing_at_the_warning() {
    on_the_stand_in("claude-first-start-types", "", |ctx, result| {
        let record = result.unwrap_or_else(|stop| panic!("{}", stop.text()));
        assert_eq!(
            received(ctx),
            "0d",
            "the program was sent the key that confirms and no other byte"
        );
        let typed: Vec<&str> = record["typed"]
            .as_array()
            .expect("the typed keys")
            .iter()
            .map(|key| key["what"].as_str().expect("what a key was"))
            .collect();
        assert_eq!(
            typed,
            [
                "the line that starts the program",
                "the key that confirms the answer"
            ],
            "the leg typed the line and the key that confirms"
        );
        let rows = stable_rows(&record);
        assert!(
            screen_shows(&rows, "development-channel warning"),
            "the screen the leg ended on is the warning: {rows:?}"
        );
        assert!(
            !screen_shows(&rows, "? for shortcuts"),
            "the leg did not type at the warning, so no composer shows: {rows:?}"
        );
        record
    });
}

/// The marker starts on the answer that exits: one key that moves it down reaches the answer that
/// trusts the folder, and the key that confirms follows.
#[test]
fn gateway_claude_first_start_moves_the_marker_down_once_where_it_starts_on_the_answer_that_exits()
{
    on_the_stand_in("claude-first-start-down", "exit-first", |ctx, result| {
        let record = result.unwrap_or_else(|stop| panic!("{}", stop.text()));
        assert_eq!(
            received(ctx),
            "1b5b420d",
            "the program was sent one key that moves the marker down and then the key that confirms"
        );
        record
    });
}

/// The key that moves the marker down does not move it: the leg stops, and the key that confirms
/// is never typed, so the answer that exits is never chosen.
#[test]
fn gateway_claude_first_start_types_no_confirming_key_where_the_marker_does_not_reach_the_answer() {
    on_the_stand_in(
        "claude-first-start-stuck",
        "exit-first,stuck",
        |ctx, result| {
            let stop = result.expect_err("the marker never reaches the answer");
            assert_eq!(stop.class, "marker_not_on_the_answer", "{}", stop.text());
            assert_eq!(
                received(ctx),
                "1b5b42",
                "the program was sent the key that moves the marker down and no key that confirms"
            );
            serde_json::json!({ "stopped": stop.class })
        },
    );
}

/// The start draws a loading frame after the answer: the screen the leg ends on is the one that
/// stays, not the first one that differs from the question.
#[test]
fn gateway_claude_first_start_ends_on_the_screen_that_stays_and_not_on_the_first_that_differs() {
    on_the_stand_in("claude-first-start-loading", "loading", |_, result| {
        let record = result.unwrap_or_else(|stop| panic!("{}", stop.text()));
        let rows = stable_rows(&record);
        assert!(
            screen_shows(&rows, "development-channel warning"),
            "the screen the leg ended on is the warning and not the loading frame: {rows:?}"
        );
        assert!(
            record["stable_screen"]["reads"].as_u64().unwrap_or(0) >= 3,
            "the screen was read at least three times: {record}"
        );
        record
    });
}
