//! How a run of the stand-in misbehaves, when a test asks it to.
//!
//! The variants are named in `STAND_IN`, separated by commas. Without any, the stand-in behaves
//! as the pinned release was measured to: its commands lead a session and a process group of their
//! own, it ends them and exits when its input ends or when it is asked to terminate, and a
//! hang-up kills it at once and leaves its commands behind. On Windows its commands run in a job
//! of their own in place of a group, and there is no request to terminate or hang-up.

/// The variable that names the variants.
pub const VARIABLE: &str = "STAND_IN";

/// The command the server starts when a turn begins, as a JSON array of the program and its
/// arguments. The agent's tool commands are what this stands in for.
pub const COMMAND_VARIABLE: &str = "STAND_IN_COMMAND";

/// The size, in bytes, the frames a test wants large are padded to: the terminal's request to start
/// a turn and the server's notification of what the agent said.
pub const PAD_VARIABLE: &str = "STAND_IN_PAD";

/// The file a server under `write-when-released` waits for before it writes. It then writes the
/// same name with `.spoke` added to say it has, and whether the write failed.
pub const SPEAK_VARIABLE: &str = "STAND_IN_SPEAK";

/// The key the terminal signs in with under the `login` variant.
pub const KEY_VARIABLE: &str = "STAND_IN_API_KEY";

/// The file a terminal under `answer-when-released` waits for before it answers the approval, one
/// under `wait-to-connect` waits for before it connects, and one under `request-when-released` or
/// `ping-when-released` waits for before it asks its question.
pub const RELEASE_VARIABLE: &str = "STAND_IN_RELEASE";

/// The file the server appends one line to when it starts (`server started`) and one for each
/// frame it reads from the terminal: `request`, `response` or `notification`, the identifier or
/// method, and the method of a request.
pub const RECEIVED_VARIABLE: &str = "STAND_IN_RECEIVED";

/// The saved conversations the server holds when it starts, separated by commas: a thread
/// identifier, or `name=identifier` for one that has a name too. A terminal started with
/// `resume <word>` can resume one by either.
pub const SAVED_VARIABLE: &str = "STAND_IN_SAVED";

/// The identifier the terminal gives its request to start a turn: under `colliding-ids` the server
/// asks for its approval under the same one.
pub const TURN: i64 = 3;

/// The program the terminal runs once, before it connects, under the `leave-a-host` variant: what an
/// agent that rewrites the host's state in the account it runs in does.
pub const LEAVE_VARIABLE: &str = "STAND_IN_LEAVE";

/// The ways a run can differ from the default.
#[derive(Clone, Debug, Default)]
pub struct Variants {
    /// The program, run with nothing after its name, is an agent a person started by hand where no
    /// gateway serves it: it draws its composer, says so, and goes on until it is ended.
    pub by_hand: bool,
    /// The server does not end when its input ends.
    pub ignore_eof: bool,
    /// The server does not end when it is asked to terminate.
    pub ignore_term: bool,
    /// The server starts its command in the server's own session and process group. The server
    /// then ends only the command itself when it goes: it cannot end the command's group without
    /// ending itself, so what the command started stays.
    pub command_shares_group: bool,
    /// The server exits when the approval it asked for is answered, leaving its command running.
    pub die_first: bool,
    /// On Windows, the job a command runs in does not end its processes when its last handle
    /// closes, so a command in a job of its own outlives a server that dies.
    #[cfg(windows)]
    pub job_stays_open: bool,
    /// The server writes a great deal to its standard error stream and goes on, in numbered lines.
    pub flood_stderr: bool,
    /// The server says its working directory and its environment on its error stream when it
    /// starts, one line each, and then goes on.
    pub report_environment: bool,
    /// The server starts a command of its own whenever it is told to end and does not: when its
    /// input ends under `ignore-eof`, and each time it is asked to terminate under `ignore-term`.
    pub spawn_late: bool,
    /// The server asks for its approval under the number the terminal gives its request to start a
    /// turn, before it answers that request, so that two requests, one from each side, carry one
    /// spelling and are outstanding at once.
    pub colliding_ids: bool,
    /// The terminal reads the server's request for an approval and does not answer it.
    pub leave_unanswered: bool,
    /// The terminal declines the approval it is asked for.
    pub decline: bool,
    /// The terminal stays connected after the turn completes, until the connection ends.
    pub stay: bool,
    /// The terminal sends the key in `STAND_IN_API_KEY` to sign in, before its turn.
    pub login: bool,
    /// The terminal's upgrade request carries an `Origin` header, as a browser's does.
    pub origin: bool,
    /// A terminal whose upgrade was refused tries once more, without the `Origin` header.
    pub retry_plain: bool,
    /// The terminal never connects: it runs until it is ended.
    pub idle: bool,
    /// The terminal stops reading once its turn is running, as a terminal that is stopped does.
    pub stop_reading: bool,
    /// The terminal writes the line `TUI: tick N` once the file `STAND_IN_RELEASE` names, with
    /// `.tickN` added, exists, for N from 1 on and in order, so that a test decides when its
    /// output happens.
    pub tick: bool,
    /// The terminal, once its turn is complete, waits for the file `STAND_IN_RELEASE` names and
    /// then asks the server who the account is.
    pub request_when_released: bool,
    /// The terminal, once its turn is complete, asks the server who the account is again and says
    /// when the answer arrives (`TUI: the server answered after the turn`), taking nothing else
    /// from it, so that a test knows the server has read everything the terminal sent before.
    pub ping_when_released: bool,
    /// The server, once the file `STAND_IN_SPEAK` names exists, writes a notification, whoever
    /// is reading, and says whether the write failed. A server whose write fails ends its commands.
    pub write_when_released: bool,
    /// The terminal does not answer the approval until the file `STAND_IN_RELEASE` names exists.
    pub answer_when_released: bool,
    /// The terminal says it is waiting, and does not connect until the file `STAND_IN_RELEASE`
    /// names exists.
    pub wait_to_connect: bool,
    /// The server asks a second approval once the first is answered, and finishes the turn when
    /// the second is answered. A terminal under `answer-when-released` waits for the file named
    /// `STAND_IN_RELEASE` with `.second` added before it answers the second.
    pub two_approvals: bool,
    /// The terminal reads the second approval and does not answer it.
    pub leave_second_unanswered: bool,
    /// The server never answers the terminal's request to start a turn.
    pub no_turn_answer: bool,
    /// A terminal under `answer-when-released` or `ping-when-released` goes on reading the
    /// connection, and saying what it reads, while it waits for its file, as a terminal that is
    /// waiting for a person does.
    pub keep_reading: bool,
    /// The server exits, with nothing said, when it reads a request to start a second turn: a
    /// server killed under a prompt a device sent after the terminal's own turn.
    pub die_on_second_turn: bool,
    /// The terminal, once the server has answered what it asked about the account, says so and
    /// waits for the file `STAND_IN_RELEASE` names with `.thread` added before it starts a
    /// thread.
    pub hold_before_thread: bool,
    /// The terminal runs the program `STAND_IN_LEAVE` names once, before it connects, and goes
    /// on when it has ended.
    pub leave_a_host: bool,
    /// The server writes the agent's record of each turn whose input holds text, as the agent's
    /// own record is written: below `sessions/<year>/<month>/<day>` in the directory `CODEX_HOME`
    /// names, one `.jsonl` file for the thread, and for each such turn one line that marks the
    /// turn's start and one that holds the prompt. It writes nothing where `CODEX_HOME` is not
    /// set, and a turn whose input is empty (the terminal's own, with no prompt typed) is no model
    /// turn and is not recorded. A terminal that a person is at, under this variant, starts no turn
    /// of its own where it has no words to start one with: the agent's turns are the ones typed at
    /// it or sent to it.
    pub write_the_record: bool,
    /// The terminal a person is at never leaves the thread it started for a conversation's title:
    /// it drops the thread without a `thread/unsubscribe`, as a terminal does whose request for the
    /// title ended in a way that left it nothing to say.
    pub keep_the_title_thread: bool,
    /// The terminal a person is at asks for a title again at every message of a conversation, as
    /// the pinned terminal does while the conversation has no name: the stand-in never names it.
    pub retitle: bool,
    /// The server answers a turn whose input asks `What is A plus B?` with the sum of the two
    /// numbers, in a message of its own before the turn ends, and the terminal writes it as a row
    /// of its own. The sum is worked out from the input.
    pub answer_the_sum: bool,
}

impl Variants {
    /// Reads the variants the environment names.
    ///
    /// # Panics
    ///
    /// Panics on a name it does not know, so a mistyped variant is not a test that passes by doing
    /// nothing.
    pub fn from_env() -> Self {
        let mut variants = Self::default();
        let text = std::env::var(VARIABLE).unwrap_or_default();
        for name in text
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            match name {
                "by-hand" => variants.by_hand = true,
                "ignore-eof" => variants.ignore_eof = true,
                "ignore-term" => {
                    // A request to terminate is a Unix signal. Windows has none, so a run that asks
                    // to ignore it would pass by doing nothing.
                    #[cfg(windows)]
                    panic!(
                        "`ignore-term` needs a request to terminate, which this platform has none of"
                    );
                    #[cfg(unix)]
                    {
                        variants.ignore_term = true;
                    }
                }
                "command-shares-group" => variants.command_shares_group = true,
                "die-first" => variants.die_first = true,
                "job-stays-open" => {
                    // Only a Windows job ends its processes when it is closed.
                    #[cfg(unix)]
                    panic!("`job-stays-open` needs a job, which this platform has none of");
                    #[cfg(windows)]
                    {
                        variants.job_stays_open = true;
                    }
                }
                "flood-stderr" => variants.flood_stderr = true,
                "report-environment" => variants.report_environment = true,
                "spawn-late" => variants.spawn_late = true,
                "colliding-ids" => variants.colliding_ids = true,
                "leave-unanswered" => variants.leave_unanswered = true,
                "decline" => variants.decline = true,
                "stay" => variants.stay = true,
                "login" => variants.login = true,
                "origin" => variants.origin = true,
                "retry-plain" => variants.retry_plain = true,
                "idle" => variants.idle = true,
                "stop-reading" => variants.stop_reading = true,
                "tick" => variants.tick = true,
                "request-when-released" => variants.request_when_released = true,
                "ping-when-released" => variants.ping_when_released = true,
                "write-when-released" => variants.write_when_released = true,
                "answer-when-released" => variants.answer_when_released = true,
                "wait-to-connect" => variants.wait_to_connect = true,
                "two-approvals" => variants.two_approvals = true,
                "leave-second-unanswered" => variants.leave_second_unanswered = true,
                "no-turn-answer" => variants.no_turn_answer = true,
                "keep-reading" => variants.keep_reading = true,
                "die-on-second-turn" => variants.die_on_second_turn = true,
                "hold-before-thread" => variants.hold_before_thread = true,
                "leave-a-host" => variants.leave_a_host = true,
                "answer-the-sum" => variants.answer_the_sum = true,
                "write-the-record" => variants.write_the_record = true,
                "keep-the-title-thread" => variants.keep_the_title_thread = true,
                "retitle" => variants.retitle = true,
                other => panic!("{VARIABLE} names a variant this program does not have: {other}"),
            }
        }
        variants
    }

    /// Runs the program `STAND_IN_LEAVE` names, and waits for it.
    ///
    /// # Panics
    ///
    /// Panics when the variable is not set, or the program does not start or does not end well.
    pub fn leave() {
        let program = std::env::var(LEAVE_VARIABLE)
            .unwrap_or_else(|_| panic!("{LEAVE_VARIABLE} names the program the terminal runs"));
        let status = std::process::Command::new(&program)
            .status()
            .unwrap_or_else(|error| panic!("{LEAVE_VARIABLE} {program}: {error}"));
        assert!(
            status.success(),
            "{LEAVE_VARIABLE} {program} ended with {status}"
        );
    }

    /// The command the server starts for a turn, if the environment names one.
    ///
    /// # Panics
    ///
    /// Panics when the variable is not a JSON array of text.
    pub fn command() -> Option<Vec<String>> {
        let text = std::env::var(COMMAND_VARIABLE).ok()?;
        let words: Vec<String> = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{COMMAND_VARIABLE} is a JSON array of text: {error}"));
        (!words.is_empty()).then_some(words)
    }

    /// The size frames are padded to, if the environment names one.
    ///
    /// # Panics
    ///
    /// Panics when the variable is not a number.
    pub fn pad() -> Option<usize> {
        let text = std::env::var(PAD_VARIABLE).ok()?;
        Some(
            text.parse()
                .unwrap_or_else(|error| panic!("{PAD_VARIABLE} is a number of bytes: {error}")),
        )
    }
}

/// The sum of the two numbers a turn's input asks for, where a text of it asks `What is A plus B?`
/// (two whole numbers), worked out here and given by nothing else.
#[must_use]
pub fn sum_asked(turn_request: &serde_json::Value) -> Option<String> {
    let items = turn_request["params"]["input"].as_array()?;
    items
        .iter()
        .filter_map(|item| item["text"].as_str())
        .find_map(|text| {
            let rest = text.split_once("What is ")?.1;
            let (first, rest) = rest.split_once(" plus ")?;
            let (second, _) = rest.split_once('?')?;
            let sum = first
                .trim()
                .parse::<u64>()
                .ok()?
                .checked_add(second.trim().parse::<u64>().ok()?)?;
            Some(sum.to_string())
        })
}

/// The command a turn's input asks to run, where a text of it says `run exactly this command and
/// nothing else: ` and then the command: what follows that, to the end of the line.
#[must_use]
pub fn command_asked(turn_request: &serde_json::Value) -> Option<String> {
    const ASKS: &str = "run exactly this command and nothing else: ";
    let items = turn_request["params"]["input"].as_array()?;
    items
        .iter()
        .filter_map(|item| item["text"].as_str())
        .find_map(|text| {
            let (_, rest) = text.split_once(ASKS)?;
            let command = rest.lines().next()?.trim();
            (!command.is_empty()).then(|| command.to_owned())
        })
}

/// A model of whether the pinned release puts `command` to the person before it runs it, under the
/// policy and sandbox the harness places for it (`on-request`, read-only). It reads no `sudo`,
/// `env`, `sh -c` or `trap` wrapper and no newline, asks for every `>`, and reads no quote. Two
/// kinds of command are put to the person:
///
/// - A forced removal, which the release flags itself and asks about whatever the model does: a
///   part of the command, between the shell's control operators, that starts with the program
///   `rm` (by its base name) and gives `--force` or a group of short options with an `f` in it,
///   before any `--`.
/// - A write by redirection (`>`, `>>`). The release asks about it only because the model's call
///   asks to run it outside the read-only sandbox, as the release's own instructions tell the model
///   to do for a command that writes; the stand-in assumes that the model asks.
///
/// Any other command runs inside the sandbox with no question, as `echo` does. The command's words
/// are split at blanks and its quotes are not read.
///
/// The rule models where the pinned build asks on a POSIX shell, so the server uses it on Unix
/// only. No build is qualified on Windows, and the port of the rule waits for one.
#[cfg(unix)]
#[must_use]
pub fn asks_first(command: &str) -> bool {
    command.contains('>') || command.split([';', '&', '|']).any(forces_a_removal)
}

/// Whether the part `segment` of a command is a forced removal, as the pinned release reads one.
#[cfg(unix)]
fn forces_a_removal(segment: &str) -> bool {
    let mut words = segment.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    program.rsplit('/').next() == Some("rm")
        && words.take_while(|word| *word != "--").any(|word| {
            word == "--force"
                || word
                    .strip_prefix('-')
                    .is_some_and(|flags| !flags.starts_with('-') && flags.contains('f'))
        })
}

/// The variable that names the directory of the agent's own configuration and record.
pub const CONFIG_VARIABLE: &str = "CODEX_HOME";

/// The text of a turn's input, its items' texts joined by a line break.
#[must_use]
pub fn prompt_of(turn_request: &serde_json::Value) -> String {
    turn_request["params"]["input"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// The year, month and day of the civil date `unix_seconds` after the epoch falls on, in UTC.
#[must_use]
pub fn civil_date(unix_seconds: u64) -> (u64, u64, u64) {
    // The days since 1970-01-01 as a proleptic Gregorian date (Hinnant's algorithm).
    let days = unix_seconds / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

/// Makes `text` as long as it takes for the whole frame `frame(text)` to be `size` bytes.
///
/// # Panics
///
/// Panics when the frame is longer than `size` with no text in it.
pub fn padded(size: usize, frame: impl Fn(&str) -> String) -> String {
    let bare = frame("").len();
    assert!(
        bare <= size,
        "a frame of {bare} bytes cannot be {size} bytes"
    );
    let text = "x".repeat(size - bare);
    let built = frame(&text);
    assert_eq!(built.len(), size);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The date a second after the epoch falls on, for dates a calendar gets wrong: a leap day, the
    /// last day before one, a century that is not a leap year's.
    #[test]
    fn the_civil_date_of_a_time_is_the_calendars() {
        for (seconds, date) in [
            (0, (1970, 1, 1)),
            (951_782_400, (2000, 2, 29)),
            (1_000_000_000, (2001, 9, 9)),
            (1_709_164_799, (2024, 2, 28)),
            (1_794_419_455, (2026, 11, 11)),
            (4_102_444_800, (2100, 1, 1)),
        ] {
            assert_eq!(civil_date(seconds), date, "{seconds}");
        }
    }
}
