//! The first start of Claude Code through the host, in the run's new folder: the program typed at
//! the managed shell once, the trust question answered for that folder, and the screen that follows
//! it read and kept, with nothing typed at it.
//!
//! The leg types from what the screen shows and from nothing else. It presses the key that
//! confirms only where the marker is on the answer that trusts the folder, and it types no key at
//! the screen after that. Its record holds every key it typed with the screen before and after the
//! key, and the screen it ended on. Before the start, two probes list the servers the program
//! shows, and the record keeps what each printed, with the run's names replaced by their words.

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
    /// The longest that one probe of the agent's servers may run.
    pub(super) probe: Duration,
}

impl Bounds {
    /// The bounds of a start of the stand-in, which answers at once.
    const STAND_IN: Self = Self {
        screen: Duration::from_secs(5),
        stable: Duration::from_secs(8),
        between: Duration::from_secs(1),
        probe: Duration::from_secs(10),
    };

    /// The bounds of a start of the real program, which loads its configuration and draws its
    /// screens in its own time.
    const REAL: Self = Self {
        screen: Duration::from_secs(60),
        stable: Duration::from_secs(90),
        between: Duration::from_secs(1),
        probe: Duration::from_secs(60),
    };
}

/// The key that moves the marker down, and the only bytes the leg types for it.
const DOWN_KEY: &str = "\u{1b}[B";

/// The key that confirms the answer under the marker: one return, and the only bytes the leg
/// types for it.
const CONFIRM_KEY: &str = "\r";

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
    /// The words of the entry in the build list: the text its first screen shows, the key of its
    /// first step and the row that step shows once the marker is on the answer that trusts the
    /// folder, the key of its second step, and the texts of a start with no sign-in.
    ///
    /// # Errors
    ///
    /// Returns why the entry cannot be read as the trust question: it names no text for the
    /// question, it gives fewer than two steps, the key of its first step is not [`DOWN_KEY`], the
    /// key of its second step is not [`CONFIRM_KEY`], or the row its first step shows does not
    /// start with the marker.
    pub(super) fn of(
        ready: &str,
        prepare: &[build::Keys],
        signed_out: &[String],
    ) -> Result<Self, String> {
        if ready.is_empty() {
            return Err("the entry names no text that the trust question shows".to_owned());
        }
        let [down, confirm, ..] = prepare else {
            return Err(format!(
                "the entry gives {} step(s) before the composer, and the trust question needs two: \
                 the key that moves the marker down and the key that confirms",
                prepare.len()
            ));
        };
        if down.input != DOWN_KEY {
            return Err(format!(
                "the key of the entry's first step is {:?}, and the leg types only {DOWN_KEY:?} to \
                 move the marker down",
                down.input
            ));
        }
        if confirm.input != CONFIRM_KEY {
            return Err(format!(
                "the key of the entry's second step is {:?}, and the leg types only {CONFIRM_KEY:?} \
                 to confirm the answer",
                confirm.input
            ));
        }
        if !down.shows.starts_with(MARKER) {
            return Err(format!(
                "the row the entry's first step shows is {:?}, which does not start with the \
                 marker {MARKER}, so the leg cannot tell where the marker stands",
                down.shows
            ));
        }
        Ok(Self {
            question: ready.to_owned(),
            down: down.input.clone(),
            answer: down.shows.clone(),
            confirm: confirm.input.clone(),
            signed_out: signed_out.to_vec(),
        })
    }

    /// The words of the entry in the build list, which the stand-in's trust question carries too.
    fn stand_in() -> Self {
        Self {
            question: "Quick safety check".to_owned(),
            down: DOWN_KEY.to_owned(),
            answer: format!("{MARKER} Yes, I trust this folder"),
            confirm: CONFIRM_KEY.to_owned(),
            signed_out: vec!["Select login method".to_owned()],
        }
    }

    /// Whether exactly one row starts with the marker and it is the row of the answer that trusts the
    /// folder.
    fn marks_the_answer(&self, rows: &[String]) -> bool {
        matches!(marker_rows(rows).as_slice(), [row] if *row == self.answer)
    }

    /// Whether the screen shows the question and exactly one row that starts with the marker: the
    /// only screen the leg decides a key from.
    fn shows_the_choice(&self, rows: &[String]) -> bool {
        screen_shows(rows, &self.question) && marker_rows(rows).len() == 1
    }
}

/// The rows of `rows` that start with the marker, once the frame around a row is trimmed away.
fn marker_rows(rows: &[String]) -> Vec<&str> {
    rows.iter()
        .map(|row| row.trim_matches(|each: char| each.is_whitespace() || "│┃║".contains(each)))
        .filter(|row| row.starts_with(MARKER))
        .collect()
}

/// Why the leg stopped, with the screen it stopped at.
#[derive(Debug)]
pub(super) struct Stop {
    /// The class of the stop.
    pub(super) class: &'static str,
    why: String,
    rows: Vec<String>,
    /// What the leg had recorded when it stopped: the keys typed with their screens and the
    /// processes of the run, and the probes where the case adds them.
    record: serde_json::Value,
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

/// The names of the run that the record does not keep, each with the word that stands for it.
#[derive(Clone, Debug, Default)]
pub(super) struct Redactions(Vec<(String, &'static str)>);

impl Redactions {
    /// The run's directories, the home the agent runs with, the person's home and the run's mark.
    pub(super) fn of(ctx: &Context, person_home: &Path) -> Self {
        let mut names: Vec<(String, &'static str)> = Vec::new();
        let mut add = |path: &Path, stands: &'static str| {
            let shown = path.display().to_string();
            let resolved = std::fs::canonicalize(path)
                .map_or_else(|_| shown.clone(), |found| found.display().to_string());
            for name in [shown, resolved] {
                if name.len() > 1 && !names.iter().any(|(held, _)| *held == name) {
                    names.push((name, stands));
                }
            }
        };
        add(&ctx.run.work(), "<work>");
        add(&ctx.run.home(), "<run home>");
        add(ctx.run.root(), "<run>");
        add(person_home, "<home>");
        let mark = ctx.run.mark().1.to_string();
        if !mark.is_empty() {
            names.push((mark, "<mark>"));
        }
        names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        Self(names)
    }

    /// `text` with each name of the run replaced by its word, the longest name first.
    fn applied(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |text, (name, stands)| {
            text.replace(name.as_str(), stands)
        })
    }
}

/// The word that the agent is started with to load a development channel.
const DEVELOPMENT_FLAG: &str = "--dangerously-load-development-channels";

/// The name of the program a command line starts: the last part of its first word.
fn program_name(command: &str) -> String {
    command
        .split_whitespace()
        .next()
        .and_then(|word| Path::new(word).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The processes of the run, one entry each: those whose command line names the run's directory
/// and each process below one of them, by the name of its program, its parent's place in the list,
/// and whether the development flag was among its arguments. No other argument is kept.
fn processes_of_the_run(ctx: &Context) -> Vec<serde_json::Value> {
    let table = match kr_e2e_m1b::run::process_table() {
        Ok(table) => table,
        Err(why) => return vec![serde_json::json!({ "unread": why })],
    };
    let root = ctx.run.root().display().to_string();
    let resolved = std::fs::canonicalize(ctx.run.root())
        .map_or_else(|_| root.clone(), |found| found.display().to_string());
    let mut members: Vec<usize> = (0..table.len())
        .filter(|at| table[*at].command.contains(&root) || table[*at].command.contains(&resolved))
        .collect();
    loop {
        let more: Vec<usize> = (0..table.len())
            .filter(|at| {
                !members.contains(at)
                    && members
                        .iter()
                        .any(|own| table[*own].pid == table[*at].parent)
            })
            .collect();
        if more.is_empty() {
            break;
        }
        members.extend(more);
    }
    members.sort_by_key(|at| table[*at].pid);
    members
        .iter()
        .map(|at| {
            let entry = &table[*at];
            serde_json::json!({
                "name": program_name(&entry.command),
                "parent": members.iter().position(|own| table[*own].pid == entry.parent),
                "development_flag": entry.command.contains(DEVELOPMENT_FLAG),
            })
        })
        .collect()
}

/// The most rows of a probe's output that the record keeps.
const PROBE_ROWS: usize = 40;

/// The most characters of a row of a probe's output that the record keeps.
const PROBE_COLUMNS: usize = 200;

/// What the error of a probe that ran out of time says.
const DID_NOT_FINISH: &str = "did not finish within";

/// The two probes of the agent's servers, each run once: what the agent lists with the package's
/// bridge in place, and what it lists with the option that makes it ignore every server but those
/// the command line names.
const PROBES: [&[&str]; 2] = [&["mcp", "list"], &["--strict-mcp-config", "mcp", "list"]];

/// The rows of `bytes` as the record keeps them: the names of the run replaced by their words, the
/// rows cut at [`PROBE_ROWS`] and each row at [`PROBE_COLUMNS`] characters, and whether anything was
/// cut.
fn kept_rows(bytes: &[u8], redactions: &Redactions) -> (Vec<String>, bool) {
    let text = String::from_utf8_lossy(bytes);
    let rows: Vec<String> = text.lines().map(|row| redactions.applied(row)).collect();
    let mut cut = rows.len() > PROBE_ROWS;
    let kept = rows
        .into_iter()
        .take(PROBE_ROWS)
        .map(|row| {
            if row.chars().count() > PROBE_COLUMNS {
                cut = true;
                row.chars().take(PROBE_COLUMNS).collect()
            } else {
                row
            }
        })
        .collect();
    (kept, cut)
}

/// Runs `program` once with `arguments`, in `work`, with `variables` and no other variable, for at
/// most `bound`, and returns what it did: its arguments, its exit code, whether it ran out of time,
/// why it did not finish, and its output rows. A program that does not finish within `bound` is
/// ended with everything it started, and the record keeps none of its output.
fn probe(
    program: &Path,
    arguments: &[&str],
    variables: &[(String, String)],
    work: &Path,
    bound: Duration,
    redactions: &Redactions,
) -> serde_json::Value {
    let mut command = std::process::Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .envs(
            variables
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
        .current_dir(work);
    let arguments: Vec<String> = arguments
        .iter()
        .map(|word| redactions.applied(word))
        .collect();
    match grouped_output(command, bound) {
        Ok(output) => {
            let (stdout, out_cut) = kept_rows(&output.stdout, redactions);
            let (stderr, err_cut) = kept_rows(&output.stderr, redactions);
            serde_json::json!({
                "arguments": arguments,
                "exit": output.status.code(),
                "timed_out": false,
                "error": null,
                "stdout": stdout,
                "stderr": stderr,
                "cut": out_cut || err_cut,
            })
        }
        Err(why) => serde_json::json!({
            "arguments": arguments,
            "exit": null,
            "timed_out": why.contains(DID_NOT_FINISH),
            "error": redactions.applied(&why),
            "stdout": [],
            "stderr": [],
            "cut": false,
        }),
    }
}

/// The two probes of the agent's servers, run once each by the program as the run placed it, with
/// the session's variables and in the run's working directory. `before_each` is called right
/// before each probe: a probe may replace a file the run placed, and the next must not run on it.
pub(super) fn probes_of_the_servers(
    ctx: &Context,
    variables: &[(String, String)],
    bound: Duration,
    person_home: &Path,
    before_each: &dyn Fn(),
) -> Vec<serde_json::Value> {
    let redactions = Redactions::of(ctx, person_home);
    PROBES
        .iter()
        .map(|arguments| {
            before_each();
            probe(
                &ctx.executable,
                arguments,
                variables,
                &ctx.run.work(),
                bound,
                &redactions,
            )
        })
        .collect()
}

/// The lines that tell what the probes did, as the live runner reads them from the log: one line
/// for each probe with how it ended, and its output rows below it.
pub(super) fn probe_lines(probes: &[serde_json::Value]) -> Vec<String> {
    let mut lines = Vec::new();
    for probe in probes {
        let arguments: Vec<&str> = probe["arguments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|word| word.as_str().unwrap_or("?"))
            .collect();
        let arguments = arguments.join(" ");
        if probe["timed_out"] == true {
            lines.push(format!("f1: probe {arguments} timed out"));
        } else if let Some(code) = probe["exit"].as_i64() {
            lines.push(format!("f1: probe {arguments} exit {code}"));
        } else {
            lines.push(format!(
                "f1: probe {arguments} did not end with a code: {}",
                probe["error"].as_str().unwrap_or("no reason")
            ));
        }
        for (stream, label) in [("stdout", "out"), ("stderr", "err")] {
            for row in probe[stream].as_array().into_iter().flatten() {
                lines.push(format!("f1:   {label} | {}", row.as_str().unwrap_or("?")));
            }
        }
        if probe["cut"] == true {
            lines.push("f1:   the output was cut".to_owned());
        }
    }
    lines
}

/// One start of the program at a terminal, and what it typed.
pub(super) struct Leg<'a> {
    person: &'a Person,
    trust: &'a Trust,
    bounds: Bounds,
    redactions: Redactions,
    typed: Vec<serde_json::Value>,
}

impl<'a> Leg<'a> {
    pub(super) fn new(
        person: &'a Person,
        trust: &'a Trust,
        bounds: Bounds,
        redactions: Redactions,
    ) -> Self {
        Self {
            person,
            trust,
            bounds,
            redactions,
            typed: Vec::new(),
        }
    }

    /// The screen's rows as the record keeps them: the names of the run replaced by their words.
    fn rows(&self) -> Vec<String> {
        trimmed(self.person.window.screen())
            .iter()
            .map(|row| self.redactions.applied(row))
            .collect()
    }

    fn stops(&self, class: &'static str, why: impl Into<String>) -> Stop {
        Stop {
            class,
            why: why.into(),
            rows: self.rows(),
            record: serde_json::Value::Null,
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

    /// Waits for the trust question with exactly one row that starts with the marker, and answers it for
    /// the folder: the key that moves the marker down only where the marker is not on the answer
    /// that trusts the folder, and the key that confirms only where it is.
    ///
    /// # Errors
    ///
    /// Stops, with no key typed, where the question does not show in time, or where it shows with
    /// no row that starts with the marker or with several. Stops where, after the key that moves the
    /// marker down, the screen does not show the question with the marker on the answer that trusts
    /// the folder: no key that confirms has been typed.
    pub(super) fn answers_the_trust_question(&mut self) -> Result<(), Stop> {
        let Some(rows) =
            self.waits_for(self.bounds.screen, |rows| self.trust.shows_the_choice(rows))
        else {
            let rows = self.rows();
            let (class, why) = if !screen_shows(&rows, &self.trust.question) {
                (
                    "trust_question_not_shown",
                    format!(
                        "the screen shows no {:?} within {:?}",
                        self.trust.question, self.bounds.screen
                    ),
                )
            } else if marker_rows(&rows).is_empty() {
                (
                    "no_marker_row",
                    format!(
                        "no row of the question starts with the marker within {:?}, so the \
                         screen does not say which answer is chosen, and no key was typed",
                        self.bounds.screen
                    ),
                )
            } else {
                (
                    "several_marker_rows",
                    format!(
                        "several rows of the question start with the marker within {:?}, so \
                         the screen does not say which answer is chosen, and no key was typed",
                        self.bounds.screen
                    ),
                )
            };
            return Err(self.stops(class, why));
        };
        let down = self.trust.down.clone();
        let confirm = self.trust.confirm.clone();
        if !self.trust.marks_the_answer(&rows) {
            self.types("the key that moves the marker down", down.as_bytes());
            if self
                .waits_for(self.bounds.screen, |rows| {
                    self.trust.shows_the_choice(rows) && self.trust.marks_the_answer(rows)
                })
                .is_none()
            {
                return Err(self.stops(
                    "marker_not_on_the_answer",
                    format!(
                        "the screen does not show the question with the marker on {:?} within \
                         {:?} of the key that moves the marker down, and the key that confirms \
                         was not typed",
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
                    record: serde_json::Value::Null,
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

    /// The record of a start that stopped: the keys typed with their screens, and the processes of
    /// the run.
    fn partial(&self, ctx: &Context) -> serde_json::Value {
        serde_json::json!({
            "typed": self.typed,
            "processes": processes_of_the_run(ctx),
        })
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
    person_home: &Path,
) -> Result<serde_json::Value, Stop> {
    let redactions = Redactions::of(ctx, person_home);
    let mut leg = Leg::new(&session.person, trust, bounds, redactions);
    leg.types_the_command(line, &|| ctx.checks_before_a_typing());
    let stable = leg
        .answers_the_trust_question()
        .and_then(|()| leg.waits_for_the_stable_screen())
        .map_err(|mut stop| {
            stop.record = leg.partial(ctx);
            stop
        })?;
    let mut record = leg.record(&stable);
    record["processes"] = serde_json::Value::Array(processes_of_the_run(ctx));
    Ok(record)
}

/// `stop` with the probes the case ran kept in its record.
pub(super) fn kept_with_probes(mut stop: Stop, probes: Vec<serde_json::Value>) -> Stop {
    stop.record["probes"] = serde_json::Value::Array(probes);
    stop
}

/// What stands for a line that held one of the strings of a login's files.
const LINE_HELD: &str = "f1: a line held a string of the login's files and is not printed";

/// What stands for the partial record of a stop that held one of the strings of a login's files.
const RECORD_HELD: &str =
    "f1: partial record held a string of the login's files and is not printed";

/// `line`, or, where it holds one of `secrets` (the strings of a login's files), the words that
/// stand for it. Every line of a first start that reaches a log, and every text it fails with, goes
/// through this.
pub(super) fn kept_out(secrets: &[String], line: String) -> String {
    if kr_e2e_agents::outcome::holding(secrets)(&line) {
        LINE_HELD.to_owned()
    } else {
        line
    }
}

/// The line that tells the partial record of a stop, or, where the record holds one of `secrets`,
/// as the line is written or as its strings, keys and numbers are decoded, the words that stand
/// for it.
pub(super) fn partial_record_line(secrets: &[String], record: &serde_json::Value) -> String {
    let held = kr_e2e_agents::outcome::holding(secrets);
    let line = format!("f1: partial record {record}");
    if held(&line) || kr_e2e_agents::outcome::holds_decoded(record, &held) {
        RECORD_HELD.to_owned()
    } else {
        line
    }
}

/// The lines a first start prints, each kept out ([`kept_out`]) where it holds one of the
/// strings of a login's files, and kept here in the order they were printed.
struct Printed<'a> {
    secrets: &'a [String],
    lines: Vec<String>,
}

impl Printed<'_> {
    /// Prints `line` to the log, kept out where it holds one of the strings.
    fn says(&mut self, line: String) {
        let line = kept_out(self.secrets, line);
        eprintln!("{line}");
        self.lines.push(line);
    }

    /// Prints the partial record of a stop to the log, kept out where it holds one of the strings.
    fn says_the_record(&mut self, record: &serde_json::Value) {
        let line = partial_record_line(self.secrets, record);
        eprintln!("{line}");
        self.lines.push(line);
    }
}

/// The strings of the login's files that the run holds: none on the stand-in route.
fn held_values(ctx: &Context) -> Vec<String> {
    match &ctx.route {
        Route::StandIn => Vec::new(),
        Route::Real(real) => real.held.values(),
    }
}

/// The line that names the run's folder, as the live runner reads it from the log to find the
/// processes of the run and the jobs of its workers.
pub(super) fn run_folder_line(folder: &Path) -> String {
    format!("f1: run folder {}", folder.display())
}

/// The lines that tell what a start did, as the live runner reads them from the log: each key
/// typed, the screen the leg ended on, and the processes of the run, or the stop and its screen.
pub(super) fn report_lines(result: &Result<serde_json::Value, Stop>) -> Vec<String> {
    let mut lines = Vec::new();
    match result {
        Ok(record) => {
            for key in record["typed"].as_array().into_iter().flatten() {
                lines.push(format!(
                    "f1: typed {} bytes {}",
                    key["what"].as_str().unwrap_or("?"),
                    key["bytes"].as_str().unwrap_or("?")
                ));
            }
            let stable = &record["stable_screen"];
            lines.push(format!(
                "f1: stable screen after {} reads in {:.1} s",
                stable["reads"],
                stable["seconds"].as_f64().unwrap_or(0.0)
            ));
            for row in stable["rows"].as_array().into_iter().flatten() {
                lines.push(format!("f1:   | {}", row.as_str().unwrap_or("?")));
            }
            for process in record["processes"].as_array().into_iter().flatten() {
                lines.push(format!(
                    "f1: process {} development_flag {}",
                    process["name"].as_str().unwrap_or("?"),
                    process["development_flag"]
                ));
            }
        }
        Err(stop) => {
            for key in stop.record["typed"].as_array().into_iter().flatten() {
                lines.push(format!(
                    "f1: typed {} bytes {}",
                    key["what"].as_str().unwrap_or("?"),
                    key["bytes"].as_str().unwrap_or("?")
                ));
            }
            lines.push(format!("f1: stop {}: {}", stop.class, stop.why));
            lines.extend(stop.rows.iter().map(|row| format!("f1:   | {row}")));
        }
    }
    lines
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
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let result = first_start(
                ctx,
                session,
                &Trust::stand_in(),
                Bounds::STAND_IN,
                "claude",
                &home,
            );
            for line in report_lines(&result) {
                eprintln!("{line}");
            }
            body(ctx, result)
        },
    );
}

/// What each key typed was, in order, as the result of a start tells it: from its record, or from
/// the record of its stop.
fn typed_of(result: &Result<serde_json::Value, Stop>) -> Vec<String> {
    let record = match result {
        Ok(record) => record,
        Err(stop) => &stop.record,
    };
    record["typed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|key| key["what"].as_str().unwrap_or("?").to_owned())
        .collect()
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
        assert_eq!(
            received(ctx),
            "0d",
            "the program was sent the key that confirms and no other byte"
        );
        assert_eq!(
            typed_of(&result),
            [
                "the line that starts the program",
                "the key that confirms the answer"
            ],
            "the leg typed the line and the key that confirms"
        );
        assert!(
            result.is_ok(),
            "the start reached a stable screen after the answer: {:?}",
            result.as_ref().err().map(Stop::text)
        );
        let record = result.unwrap_or_default();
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
            assert_eq!(
                received(ctx),
                "1b5b42",
                "the program was sent the key that moves the marker down and no key that confirms"
            );
            assert!(
                result.is_err(),
                "the marker never reaches the answer, so the start is a stop: {:?}",
                result.as_ref().ok()
            );
            let stop = result.unwrap_err();
            assert_eq!(stop.class, "marker_not_on_the_answer", "{}", stop.text());
            serde_json::json!({ "stopped": stop.class })
        },
    );
}

/// The question is drawn first and its answers a moment later: the leg types nothing at the screen
/// that has no answer, and the key that confirms alone once the answers show.
#[test]
fn gateway_claude_first_start_types_no_key_before_the_answers_of_the_question_show() {
    on_the_stand_in(
        "claude-first-start-late-answers",
        "late-answers",
        |ctx, result| {
            assert_eq!(
                received(ctx),
                "0d",
                "the program was sent the key that confirms and no key that moves the marker down"
            );
            assert!(
                result.is_ok(),
                "the start reached the screen after the answer: {:?}",
                result.as_ref().err().map(Stop::text)
            );
            result.unwrap_or_default()
        },
    );
}

/// No row of the question starts with the marker: the leg stops and types no key.
#[test]
fn gateway_claude_first_start_types_no_key_where_no_row_of_the_question_has_the_marker() {
    on_the_stand_in(
        "claude-first-start-no-marker",
        "no-marker",
        |ctx, result| {
            assert_eq!(
                received(ctx),
                "",
                "the program was sent no byte, since no row showed the marker"
            );
            assert!(
                result
                    .as_ref()
                    .err()
                    .is_some_and(|stop| stop.class == "no_marker_row"),
                "the leg stopped with the class no_marker_row: {:?}",
                result.as_ref().err().map(Stop::text)
            );
            serde_json::json!({ "stopped": "no_marker_row" })
        },
    );
}

/// Two rows of the question start with the marker: the leg stops and types no key.
#[test]
fn gateway_claude_first_start_types_no_key_where_two_rows_of_the_question_have_the_marker() {
    on_the_stand_in(
        "claude-first-start-two-markers",
        "two-markers",
        |ctx, result| {
            assert_eq!(
                received(ctx),
                "",
                "the program was sent no byte, since two rows showed the marker"
            );
            assert!(
                result
                    .as_ref()
                    .err()
                    .is_some_and(|stop| stop.class == "several_marker_rows"),
                "the leg stopped with the class several_marker_rows: {:?}",
                result.as_ref().err().map(Stop::text)
            );
            serde_json::json!({ "stopped": "several_marker_rows" })
        },
    );
}

/// The question goes off the screen after the key that moves the marker down, and the row of the
/// answer stays with the marker on it: the leg stops, and types no key that confirms.
#[test]
fn gateway_claude_first_start_types_no_confirming_key_where_the_question_goes_after_the_down_key() {
    on_the_stand_in(
        "claude-first-start-question-gone-after-down",
        "exit-first,question-gone-after-down",
        |ctx, result| {
            assert_eq!(
                received(ctx),
                "1b5b42",
                "the program was sent the key that moves the marker down and no key that confirms"
            );
            assert!(
                result
                    .as_ref()
                    .err()
                    .is_some_and(|stop| stop.class == "marker_not_on_the_answer"),
                "the leg stopped with the class marker_not_on_the_answer: {:?}",
                result.as_ref().err().map(Stop::text)
            );
            serde_json::json!({ "stopped": "marker_not_on_the_answer" })
        },
    );
}

/// A string of a login's files that a screen shows is kept out of every line the start prints, out
/// of the text it fails with, and out of the files the run saves: the log lines and the result are
/// written to files and read back for the string.
#[test]
fn gateway_claude_first_start_keeps_a_held_string_out_of_what_a_stop_prints_and_saves() {
    let secret = "synthetic-held-string-7f3c19a2e4b8d605";
    let setup = Setup {
        claude_code: Some(claude_recipe::Program::Built(PROGRAM)),
        no_login: true,
        record: true,
        ..Setup::default()
    };
    run_case_in(
        setup,
        "claude-first-start",
        "claude-first-start-held-string",
        "claude_first_start",
        &format!("signed-out,shows-{secret}"),
        |ctx, session| {
            let secrets = vec![secret.to_owned()];
            let started = records_a_first_start(ctx, session, &secrets);
            let stop = started
                .record
                .as_ref()
                .expect_err("the screen that offers a login method is a stop");
            assert!(
                stop.text().contains(secret) && stop.record.to_string().contains(secret),
                "the screen of the stop and its partial record show the string"
            );
            let printed = started.printed.join("\n");
            assert!(
                !printed.contains(secret),
                "no line the start printed holds the string"
            );
            assert!(
                started.printed.iter().any(|line| line == LINE_HELD)
                    && started.printed.iter().any(|line| line == RECORD_HELD),
                "the row of the screen and the partial record are each replaced by their words"
            );
            let text = started.stop_text.clone().unwrap_or_default();
            assert!(
                !text.is_empty() && !text.contains(secret),
                "the text the stop fails with holds no string and is not empty"
            );
            let log = ctx.run.root().join("held-string-log.txt");
            std::fs::write(&log, &printed).expect("the log lines are written to a file");
            let result = ctx.run.root().join("held-string-result.jsonl");
            Outcome::failed(
                "claude-first-start-held-string",
                "claude_first_start",
                &text,
                serde_json::json!({ "partial": stop.record }),
            )
            .without(&secrets)
            .append(&result);
            for saved in [&log, &result] {
                let read = std::fs::read_to_string(saved).expect("the saved file is read back");
                assert!(
                    !read.is_empty() && !read.contains(secret),
                    "the saved file {} is not empty and holds no string",
                    saved.display()
                );
            }
            serde_json::json!({ "stopped": stop.class })
        },
    );
}

/// A string of a login's files with a quote and a backslash in it is written escaped in the line
/// that tells a partial record, where the string itself is not found: the record is searched as it
/// is decoded too.
#[test]
fn gateway_claude_first_start_keeps_out_a_held_string_that_the_record_line_escapes() {
    let secret = "synthetic\"held\\string-4d8e";
    let record = serde_json::json!({ "screen": [format!("a row with {secret} in it")] });
    let line = partial_record_line(&[], &record);
    assert!(
        line.contains("synthetic") && !line.contains(secret),
        "the line writes the string escaped: {line}"
    );
    assert_eq!(
        partial_record_line(&[secret.to_owned()], &record),
        RECORD_HELD,
        "the record that holds the string is replaced by its words"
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

/// The start shows that the agent is not signed in after the answer: the leg stops there and
/// types nothing after the key that confirms.
#[test]
fn gateway_claude_first_start_stops_at_a_screen_that_says_the_agent_is_not_signed_in() {
    on_the_stand_in(
        "claude-first-start-signed-out",
        "signed-out",
        |ctx, result| {
            assert_eq!(
                received(ctx),
                "0d",
                "the program was sent the key that confirms and no other byte"
            );
            assert!(
                result.is_err(),
                "a start with no sign-in is a stop: {:?}",
                result.as_ref().ok()
            );
            let stop = result.unwrap_err();
            assert_eq!(stop.class, "signed_out", "{}", stop.text());
            serde_json::json!({ "stopped": stop.class })
        },
    );
}

/// The trust question does not show: the leg stops after its bound and nothing is typed at the
/// program.
#[test]
fn gateway_claude_first_start_stops_where_the_trust_question_does_not_show() {
    on_the_stand_in(
        "claude-first-start-no-question",
        "no-trust",
        |ctx, result| {
            let stop = result.expect_err("a start that asks no trust question is a stop");
            assert_eq!(stop.class, "trust_question_not_shown", "{}", stop.text());
            assert_eq!(
                received(ctx),
                "",
                "the program was sent no byte, since the question never showed"
            );
            serde_json::json!({ "stopped": stop.class })
        },
    );
}

/// The screen names the run's directories, the home and the mark: the record keeps a word for
/// each, and none of the names.
#[test]
fn gateway_claude_first_start_keeps_no_name_of_the_run_in_its_record() {
    on_the_stand_in("claude-first-start-leak", "leak", |ctx, result| {
        let record = result.unwrap_or_else(|stop| panic!("{}", stop.text()));
        let kept = record.to_string();
        let names = [
            ctx.run.work().display().to_string(),
            ctx.run.home().display().to_string(),
            ctx.run.root().display().to_string(),
            ctx.run.mark().1.to_string(),
        ];
        for name in names {
            assert!(
                !kept.contains(&name),
                "the record holds the name {name:?} of the run: {kept}"
            );
        }
        let rows = stable_rows(&record);
        for word in ["<work>", "<run home>", "<mark>"] {
            assert!(
                screen_shows(&rows, word),
                "the record shows {word} where the screen named the run: {rows:?}"
            );
        }
        record
    });
}

/// The record names the processes of the run: one program named `claude`, started with the
/// development flag, and no argument beyond that flag.
#[test]
fn gateway_claude_first_start_records_the_processes_of_the_run_by_name_and_the_flag_alone() {
    on_the_stand_in("claude-first-start-processes", "", |_, result| {
        let record = result.unwrap_or_else(|stop| panic!("{}", stop.text()));
        let programs: Vec<&serde_json::Value> = record["processes"]
            .as_array()
            .expect("the record holds the processes")
            .iter()
            .filter(|process| process["name"] == "claude")
            .collect();
        assert_eq!(
            programs.len(),
            1,
            "one process of the run is named claude: {}",
            record["processes"]
        );
        assert_eq!(
            programs[0]["development_flag"],
            serde_json::json!(true),
            "the program was started with the development flag: {}",
            record["processes"]
        );
        assert!(
            !record["processes"].to_string().contains("plugin:"),
            "no argument but the flag is kept: {}",
            record["processes"]
        );
        record
    });
}

/// The lines the live runner reads: each key typed with its bytes, the stable screen with its
/// rows, and the processes; and, for a stop, its class and its screen.
#[test]
fn gateway_claude_first_start_reports_each_key_the_screen_and_the_processes_in_lines() {
    let record = serde_json::json!({
        "typed": [
            { "what": "the line that starts the program", "bytes": "636c617564650d" },
            { "what": "the key that confirms the answer", "bytes": "0d" },
        ],
        "stable_screen": { "rows": ["a row"], "reads": 3, "seconds": 1.25 },
        "processes": [{ "name": "claude", "parent": null, "development_flag": true }],
    });
    assert_eq!(
        report_lines(&Ok(record)),
        [
            "f1: typed the line that starts the program bytes 636c617564650d",
            "f1: typed the key that confirms the answer bytes 0d",
            "f1: stable screen after 3 reads in 1.2 s",
            "f1:   | a row",
            "f1: process claude development_flag true",
        ],
        "each line the runner reads is as the runner reads it"
    );
    let stop = Stop {
        class: "signed_out",
        why: "the screen shows \"x\"".to_owned(),
        rows: vec!["a row".to_owned()],
        record: serde_json::Value::Null,
    };
    assert_eq!(
        report_lines(&Err(stop)),
        [
            "f1: stop signed_out: the screen shows \"x\"",
            "f1:   | a row"
        ],
        "a stop is told by its class and its screen"
    );
}

/// The marker does not reach the answer: the stop keeps the line and the key that moved the marker
/// down, each with the screen before and after it, and the processes of the run.
#[test]
fn gateway_claude_first_start_keeps_the_keys_and_the_processes_in_the_record_of_a_stop() {
    on_the_stand_in(
        "claude-first-start-partial",
        "exit-first,stuck",
        |_, result| {
            let record = result
                .as_ref()
                .err()
                .map(|stop| stop.record.clone())
                .unwrap_or_default();
            let typed: Vec<&str> = record["typed"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|key| key["what"].as_str().unwrap_or("?"))
                .collect();
            assert_eq!(
                typed,
                [
                    "the line that starts the program",
                    "the key that moves the marker down"
                ],
                "the record of the stop holds the keys typed: {record}"
            );
            assert!(
                record["typed"][1]["before"].is_array() && record["typed"][1]["after"].is_array(),
                "each key keeps the screen before and after it: {record}"
            );
            assert!(
                record["processes"].is_array(),
                "the record of the stop holds the processes of the run: {record}"
            );
            serde_json::json!({ "stopped": record })
        },
    );
}

/// A stop is told with the keys typed before it, in the lines the live runner reads.
#[test]
fn gateway_claude_first_start_tells_the_keys_typed_before_a_stop_in_lines() {
    let stop = Stop {
        class: "marker_not_on_the_answer",
        why: "the marker did not move".to_owned(),
        rows: vec!["a row".to_owned()],
        record: serde_json::json!({
            "typed": [
                { "what": "the line that starts the program", "bytes": "636c617564650d" },
                { "what": "the key that moves the marker down", "bytes": "1b5b42" },
            ],
        }),
    };
    assert_eq!(
        report_lines(&Err(stop)),
        [
            "f1: typed the line that starts the program bytes 636c617564650d",
            "f1: typed the key that moves the marker down bytes 1b5b42",
            "f1: stop marker_not_on_the_answer: the marker did not move",
            "f1:   | a row"
        ],
        "the keys typed come before the stop"
    );
}

/// The probes the case ran are kept in the record of a stop beside the keys.
#[test]
fn gateway_claude_first_start_keeps_the_probes_in_the_record_of_a_stop() {
    let stop = Stop {
        class: "signed_out",
        why: "the screen shows \"x\"".to_owned(),
        rows: Vec::new(),
        record: serde_json::json!({ "typed": [{ "what": "a key", "bytes": "0d" }] }),
    };
    let probes = vec![
        serde_json::json!({ "arguments": ["mcp", "list"] }),
        serde_json::json!({ "arguments": ["--strict-mcp-config", "mcp", "list"] }),
    ];
    let kept = kept_with_probes(stop, probes.clone());
    assert_eq!(
        kept.record["probes"],
        serde_json::json!(probes),
        "the record of the stop holds the two probes: {}",
        kept.record
    );
    assert_eq!(
        kept.record["typed"][0]["bytes"],
        serde_json::json!("0d"),
        "the keys typed are still in the record: {}",
        kept.record
    );
}

/// Runs `body` over the probes of the stand-in's servers, run on the stand-in route, with the
/// variables of the run's session.
fn probes_on_the_stand_in(
    case: &str,
    body: impl FnOnce(&Context, Vec<serde_json::Value>) -> serde_json::Value,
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
        "",
        |ctx, session| {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let probes = probes_of_the_servers(
                ctx,
                &ctx.variables(&session.host),
                Bounds::STAND_IN.probe,
                &home,
                &|| ctx.checks_the_placed_files(),
            );
            for line in probe_lines(&probes) {
                eprintln!("{line}");
            }
            body(ctx, probes)
        },
    );
}

/// The first probe, with no option, lists the server of the package; the second, with the option
/// that ignores every server the command line does not name, lists none. Each runs once and ends
/// with the code 0.
#[test]
fn gateway_claude_first_start_runs_the_two_probes_once_each_and_keeps_what_each_listed() {
    probes_on_the_stand_in("claude-first-start-probes", |_, probes| {
        assert_eq!(probes.len(), 2, "two probes ran, one of each: {probes:?}");
        assert_eq!(
            probes[0]["arguments"],
            serde_json::json!(["mcp", "list"]),
            "the first probe lists the servers with no option: {probes:?}"
        );
        assert_eq!(
            probes[1]["arguments"],
            serde_json::json!(["--strict-mcp-config", "mcp", "list"]),
            "the second probe lists them with the option that ignores the others: {probes:?}"
        );
        for (probe, shows) in probes.iter().zip(["servers kalareach", "servers none"]) {
            assert_eq!(
                probe["exit"],
                serde_json::json!(0),
                "it ended with the code 0: {probe}"
            );
            assert!(
                probe["stdout"].to_string().contains(shows),
                "its output shows {shows:?}: {probe}"
            );
        }
        serde_json::json!(probes)
    });
}

/// A probe may replace a file the run placed, such as the program the shell finds by name. The
/// files are checked right before each probe: the first probe runs on the files as they were
/// placed, and the second does not run where the first replaced one.
#[test]
fn gateway_claude_first_start_checks_the_placed_files_before_each_probe() {
    if std::env::var_os(BUILD_VARIABLE).is_some_and(|value| !value.is_empty()) {
        return;
    }
    let shell = match shells::managed_zsh() {
        Ok(shell) => shell,
        Err(why) if shells::required() => panic!("the managed shell: {why}"),
        Err(why) => {
            eprintln!("skipping: {why}");
            return;
        }
    };
    let mut ctx = Context::new(
        shell,
        Route::StandIn,
        Run::start("claude-first-start-probes-placed"),
        runtime(),
    );
    ctx.claude_code = Some(claude_recipe::Program::Built(PROGRAM));
    ctx.place();
    let placed = ctx.run.root().join(claude_recipe::CLAUDE_PLACE);
    let elsewhere = ctx.run.root().join("elsewhere");
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let checked = std::cell::Cell::new(0_u32);
    let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        probes_of_the_servers(&ctx, &[], Bounds::STAND_IN.probe, &home, &|| {
            checked.set(checked.get() + 1);
            if checked.get() == 2 {
                std::fs::write(&elsewhere, b"another program").expect("another file");
                std::fs::remove_file(&placed).expect("the program removed");
                std::os::unix::fs::symlink(&elsewhere, &placed).expect("a link in its place");
            }
            ctx.checks_the_placed_files();
        })
    }));
    ctx.run.closing_check().expect("nothing runs");
    assert_eq!(
        checked.get(),
        2,
        "the files were checked before the first probe, which passed, and before the second, \
         which was refused"
    );
    let said = refused
        .err()
        .map(|panic| panic_text(&*panic))
        .unwrap_or_default();
    assert!(
        said.contains(ISOLATION_UNPROVEN) && said.contains("symbolic link"),
        "the second probe was refused for the program the first replaced: {said}"
    );
}

/// A probe gets the variables it is given and no other, and starts in the folder it is given.
#[test]
fn gateway_claude_first_start_starts_a_probe_with_the_variables_and_the_folder_it_is_given() {
    let work = std::fs::canonicalize(std::env::temp_dir()).expect("a folder to start in");
    let variables = vec![("ONLY_THIS".to_owned(), "1".to_owned())];
    let bound = Duration::from_secs(10);
    let environment = probe(
        Path::new("/usr/bin/env"),
        &[],
        &variables,
        &work,
        bound,
        &Redactions::default(),
    );
    let rows = environment["stdout"].to_string();
    assert!(
        rows.contains("ONLY_THIS=1"),
        "the probe holds the variable it was given: {environment}"
    );
    assert!(
        !rows.contains("PATH=") && !rows.contains("HOME="),
        "the probe holds no variable of the test that started it: {environment}"
    );
    let folder = probe(
        Path::new("/bin/pwd"),
        &[],
        &variables,
        &work,
        bound,
        &Redactions::default(),
    );
    assert_eq!(
        folder["stdout"],
        serde_json::json!([work.display().to_string()]),
        "the probe started in the folder it was given: {folder}"
    );
}

/// A probe that does not finish within its bound is ended with what it started, and the record
/// says it ran out of time, with no exit code and no output.
#[test]
fn gateway_claude_first_start_ends_a_probe_that_runs_out_of_time_and_what_it_started() {
    let work = std::fs::canonicalize(std::env::temp_dir()).expect("a folder to start in");
    let marked = mark();
    let ended = probe(
        Path::new("/bin/sh"),
        &["-c", &format!("sleep 30; : {marked}")],
        &[("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        &work,
        Duration::from_secs(1),
        &Redactions::default(),
    );
    assert_eq!(
        ended["timed_out"],
        serde_json::json!(true),
        "the record says the probe ran out of time: {ended}"
    );
    assert_eq!(
        ended["exit"],
        serde_json::Value::Null,
        "a probe that was ended has no exit code: {ended}"
    );
    let table = kr_e2e_m1b::run::process_table().expect("the process table");
    assert!(
        !table.iter().any(|entry| entry.command.contains(&marked)),
        "nothing the probe started is still running"
    );
}

/// The probe's output names the run's directory: the record keeps the word for it in the rows of
/// both streams and in the arguments, and not the name.
#[test]
fn gateway_claude_first_start_keeps_no_name_of_the_run_in_what_a_probe_printed() {
    let work = std::fs::canonicalize(std::env::temp_dir()).expect("a folder to start in");
    let name = format!("/run/{}", mark());
    let redactions = Redactions(vec![(name.clone(), "<run>")]);
    let said = probe(
        Path::new("/bin/sh"),
        &["-c", &format!("echo {name}/out; echo err {name} >&2")],
        &[],
        &work,
        Duration::from_secs(10),
        &redactions,
    );
    assert_eq!(
        said["stdout"],
        serde_json::json!(["<run>/out"]),
        "the row of the output names the run by its word: {said}"
    );
    assert_eq!(
        said["stderr"],
        serde_json::json!(["err <run>"]),
        "the row of the error output names the run by its word: {said}"
    );
    assert!(
        !said.to_string().contains(&name),
        "the record holds the name of the run: {said}"
    );
}

/// A probe that prints more than the record keeps is cut at 40 rows, and a row at 200 characters,
/// and the record says it was cut.
#[test]
fn gateway_claude_first_start_cuts_what_a_probe_printed_at_forty_rows_of_two_hundred_characters() {
    let work = std::fs::canonicalize(std::env::temp_dir()).expect("a folder to start in");
    let run = |script: &str| {
        probe(
            Path::new("/bin/sh"),
            &["-c", script],
            &[],
            &work,
            Duration::from_secs(10),
            &Redactions::default(),
        )
    };
    let rows = run("i=0; while [ \"$i\" -lt 60 ]; do echo \"row$i\"; i=$((i+1)); done");
    assert_eq!(
        rows["stdout"].as_array().map(Vec::len),
        Some(40),
        "sixty rows are cut to forty: {rows}"
    );
    assert_eq!(
        rows["cut"],
        serde_json::json!(true),
        "the record says it cut: {rows}"
    );
    let long = run("printf '%0300d\\n' 0");
    assert_eq!(
        long["stdout"][0].as_str().map(str::len),
        Some(200),
        "a row of three hundred characters is cut to two hundred: {long}"
    );
    let short = run("echo one");
    assert_eq!(
        short["cut"],
        serde_json::json!(false),
        "nothing was cut: {short}"
    );
}

/// The lines the live runner reads for the probes: one for each, with its exit code or the word
/// that it ran out of time, and its output rows below it.
#[test]
fn gateway_claude_first_start_reports_each_probe_and_its_rows_in_lines() {
    let probes = [
        serde_json::json!({
            "arguments": ["mcp", "list"], "exit": 0, "timed_out": false, "error": null,
            "stdout": ["a server"], "stderr": ["a warning"], "cut": true,
        }),
        serde_json::json!({
            "arguments": ["--strict-mcp-config", "mcp", "list"], "exit": null,
            "timed_out": true, "error": "it did not finish within 60s",
            "stdout": [], "stderr": [], "cut": false,
        }),
    ];
    assert_eq!(
        probe_lines(&probes),
        [
            "f1: probe mcp list exit 0",
            "f1:   out | a server",
            "f1:   err | a warning",
            "f1:   the output was cut",
            "f1: probe --strict-mcp-config mcp list timed out",
        ],
        "each line the runner reads is as the runner reads it"
    );
}

/// The line the live runner reads to find the run's folder holds the folder and nothing else.
#[test]
fn gateway_claude_first_start_names_the_runs_folder_in_the_line_the_runner_reads() {
    assert_eq!(
        run_folder_line(Path::new("/tmp/0123abcd")),
        "f1: run folder /tmp/0123abcd",
        "the line is as the runner reads it"
    );
}

/// The steps and texts of an entry that the leg reads the trust question from.
fn entry_steps() -> Vec<build::Keys> {
    vec![
        build::Keys {
            input: "\u{1b}[B".to_owned(),
            shows: format!("{MARKER} Yes, I trust this folder"),
        },
        build::Keys {
            input: "\r".to_owned(),
            shows: "development".to_owned(),
        },
    ]
}

/// The entry's question, its two keys, the row of the answer that trusts the folder and its
/// sign-out texts are the leg's: the first key moves the marker down, the second confirms.
#[test]
fn gateway_claude_first_start_reads_the_trust_question_from_the_entrys_steps() {
    let trust = Trust::of(
        "Quick safety check",
        &entry_steps(),
        &["Select login method".to_owned()],
    )
    .expect("an entry with the trust question");
    assert_eq!(
        trust.question, "Quick safety check",
        "the question the screen shows"
    );
    assert_eq!(
        trust.down, "\u{1b}[B",
        "the key of the first step moves the marker down"
    );
    assert_eq!(trust.confirm, "\r", "the key of the second step confirms");
    assert_eq!(
        trust.answer,
        format!("{MARKER} Yes, I trust this folder"),
        "the row the first step shows is the row of the answer that trusts the folder"
    );
    assert_eq!(
        trust.signed_out,
        ["Select login method"],
        "the texts of a start with no sign-in"
    );
}

/// An entry with no question or fewer than two steps is refused, with what it lacks.
#[test]
fn gateway_claude_first_start_refuses_an_entry_with_no_question_or_fewer_than_two_steps() {
    let steps = entry_steps();
    let no_question = Trust::of("", &steps, &[]);
    assert!(
        no_question.is_err(),
        "an entry with no question is refused: {no_question:?}"
    );
    let no_question = no_question.err().unwrap_or_default();
    assert!(
        no_question.contains("names no text"),
        "the refusal says the question is missing: {no_question}"
    );
    let one_step = Trust::of("Quick safety check", &steps[..1], &[]);
    assert!(
        one_step.is_err(),
        "an entry with one step is refused: {one_step:?}"
    );
    let one_step = one_step.err().unwrap_or_default();
    assert!(
        one_step.contains("gives 1 step(s)"),
        "the refusal says how many steps the entry gives: {one_step}"
    );
    let none = Trust::of("Quick safety check", &[], &[]);
    assert!(none.is_err(), "an entry with no step is refused: {none:?}");
    let none = none.err().unwrap_or_default();
    assert!(
        none.contains("gives 0 step(s)"),
        "the refusal says how many steps the entry gives: {none}"
    );
}

/// An entry whose first step shows a row that does not start with the marker is refused: the leg
/// could not tell from it where the marker stands.
#[test]
fn gateway_claude_first_start_refuses_an_entry_whose_answer_row_has_no_marker() {
    let mut steps = entry_steps();
    steps[0].shows = "Yes, I trust this folder".to_owned();
    let refused = Trust::of("Quick safety check", &steps, &[]);
    assert!(
        refused.is_err(),
        "an entry whose answer row has no marker is refused: {refused:?}"
    );
    let refused = refused.err().unwrap_or_default();
    assert!(
        refused.contains("does not start with the marker"),
        "the refusal says the row has no marker: {refused}"
    );
}

/// An entry whose key that moves the marker down also confirms is refused: the leg would type a key
/// beyond the one answer it may give.
#[test]
fn gateway_claude_first_start_refuses_a_down_key_that_also_confirms() {
    let mut steps = entry_steps();
    steps[0].input = "\u{1b}[B\r".to_owned();
    let refused = Trust::of("Quick safety check", &steps, &[]);
    assert!(
        refused.is_err(),
        "the entry's first key is the down key and a return, and it is refused: {refused:?}"
    );
    let why = refused.err().unwrap_or_default();
    assert!(
        why.contains("first step"),
        "the refusal names the first step: {why}"
    );
}

/// An entry whose key that confirms is two returns is refused: the leg would type a second key
/// after the answer.
#[test]
fn gateway_claude_first_start_refuses_a_confirming_key_of_two_returns() {
    let mut steps = entry_steps();
    steps[1].input = "\r\r".to_owned();
    let refused = Trust::of("Quick safety check", &steps, &[]);
    assert!(
        refused.is_err(),
        "the entry's second key is two returns, and it is refused: {refused:?}"
    );
    let why = refused.err().unwrap_or_default();
    assert!(
        why.contains("second step"),
        "the refusal names the second step: {why}"
    );
}

/// An entry whose first key is not the one that moves the marker down is refused, whatever it is:
/// the up key, a letter, no bytes, and two down keys.
#[test]
fn gateway_claude_first_start_refuses_any_first_key_but_the_one_that_moves_the_marker_down() {
    for key in ["\u{1b}[A", "j", "", "\u{1b}[B\u{1b}[B"] {
        let mut steps = entry_steps();
        steps[0].input = key.to_owned();
        let refused = Trust::of("Quick safety check", &steps, &[]);
        assert!(
            refused.is_err(),
            "the entry's first key {key:?} is refused: {refused:?}"
        );
    }
}

/// An entry whose second key is not one return is refused, whatever it is: a letter, a line feed,
/// no bytes, and a return with a line feed.
#[test]
fn gateway_claude_first_start_refuses_any_second_key_but_one_return() {
    for key in ["y", "\n", "", "\r\n"] {
        let mut steps = entry_steps();
        steps[1].input = key.to_owned();
        let refused = Trust::of("Quick safety check", &steps, &[]);
        assert!(
            refused.is_err(),
            "the entry's second key {key:?} is refused: {refused:?}"
        );
    }
}

/// The first start of Claude Code through the host, on the route the run was given: the shell's
/// environment read at its prompt, the files that would load the person's own settings shown absent
/// where the route is a real one, the two probes of the agent's servers, then the one start, and
/// the record of both, or the stop that ended the start. Where a file of the recipe is not in
/// place, it returns before the probes with that file named and no record.
///
/// # Panics
///
/// Panics where a file the run placed or the shell's environment is not as it was written.
fn records_a_first_start(ctx: &Context, session: &Session<'_>, secrets: &[String]) -> FirstStart {
    let mut printed = Printed {
        secrets,
        lines: Vec::new(),
    };
    let (trust, bounds, line, home, real) = match &ctx.route {
        Route::StandIn => (
            Trust::stand_in(),
            Bounds::STAND_IN,
            "claude".to_owned(),
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()),
            None,
        ),
        Route::Real(real) => (
            Trust::of(
                &real.account.ready,
                &real.account.prepare,
                &real.account.signed_out,
            )
            .unwrap_or_else(|why| panic!("{ISOLATION_UNPROVEN} {why}")),
            Bounds::REAL,
            real.typed(&[]),
            real.home.clone(),
            Some(real),
        ),
    };
    match session
        .person
        .reads_the_environment(&session.person.expected)
    {
        Ok(compared) => printed.says(compared),
        Err(why) => panic!("{}", kept_out(secrets, why)),
    }
    if real.is_none() {
        session.host.agent_is_a_stand_in();
    }
    session.host.agent_starts();
    let absent = real.map(|real| {
        let absent = real.absent_list(&ctx.run);
        real.checks_absent(&ctx.run, &absent);
        absent
    });
    let missing_recipe_files = claude_recipe::recipe_files_missing(ctx);
    if !missing_recipe_files.is_empty() {
        return FirstStart {
            record: Ok(serde_json::Value::Null),
            missing_recipe_files,
            received_before_the_start: None,
            printed: printed.lines,
            stop_text: None,
        };
    }
    let probes = probes_of_the_servers(
        ctx,
        &ctx.without_login(&ctx.variables(&session.host)),
        bounds.probe,
        &home,
        &|| ctx.checks_the_placed_files(),
    );
    if let (Some(real), Some(absent)) = (real, &absent) {
        real.checks_absent(&ctx.run, absent);
    }
    for shown in probe_lines(&probes) {
        printed.says(shown);
    }
    let received_before_the_start = real.is_none().then(|| received(ctx));
    let started = first_start(ctx, session, &trust, bounds, &line, &home);
    for shown in report_lines(&started) {
        printed.says(shown);
    }
    let mut stop_text = None;
    let record = match started {
        Ok(mut record) => {
            record["probes"] = serde_json::Value::Array(probes);
            Ok(record)
        }
        Err(stop) => {
            let stop = kept_with_probes(stop, probes);
            printed.says_the_record(&stop.record);
            stop_text = Some(kept_out(secrets, stop.text()));
            Err(stop)
        }
    };
    FirstStart {
        record,
        missing_recipe_files,
        received_before_the_start,
        printed: printed.lines,
        stop_text,
    }
}

/// What a first start showed: its record or the stop that ended it, the files of the recipe that
/// were not in place before the probes, and, on the stand-in route, the bytes the program had
/// received after the probes and before the start. It also holds each line the start printed to
/// the log, and the text of the stop that ended it, both kept out of the strings of a login's files.
struct FirstStart {
    record: Result<serde_json::Value, Stop>,
    missing_recipe_files: Vec<&'static str>,
    received_before_the_start: Option<String>,
    printed: Vec<String>,
    stop_text: Option<String>,
}

/// The first start of Claude Code through the host, once, in the run's new folder, with the two
/// probes of its servers before it and nothing typed at the screen after the answer. On the
/// stand-in route it is a case; on a real route, which `KR_AGENTS_GATEWAY_BUILD` names, it is the
/// live step, and no case runs it.
#[test]
fn gateway_claude_code_first_start() {
    let real_asked = std::env::var_os(BUILD_VARIABLE).is_some_and(|value| !value.is_empty());
    let setup = Setup {
        claude_code: (!real_asked).then_some(claude_recipe::Program::Built(PROGRAM)),
        no_login: true,
        record: true,
        ..Setup::default()
    };
    run_case_in(
        setup,
        "claude-first-start",
        "claude-code-first-start",
        "claude_first_start::gateway_claude_code_first_start",
        "",
        |ctx, session| {
            let secrets = held_values(ctx);
            let started = records_a_first_start(ctx, session, &secrets);
            assert!(
                started.missing_recipe_files.is_empty(),
                "the recipe's files {:?} are in place before the program is probed",
                started.missing_recipe_files
            );
            if matches!(ctx.route, Route::StandIn) {
                assert_eq!(
                    started.received_before_the_start.as_deref(),
                    Some(""),
                    "the probes typed nothing at the program, and nothing was typed before them"
                );
            }
            let stop_text = started.stop_text;
            let record = started
                .record
                .unwrap_or_else(|_| panic!("{}", stop_text.unwrap_or_default()));
            assert!(
                record["probes"].as_array().map(Vec::len) == Some(2),
                "{}",
                kept_out(
                    &secrets,
                    format!("the record holds the two probes: {record}")
                )
            );
            record
        },
    );
}

/// Claude Code's configuration is the recipe's directory below the run's home, and not the one the
/// other agent keeps its configuration in.
#[test]
fn gateway_claude_first_start_names_the_configuration_directory_below_the_runs_home() {
    assert_eq!(
        claude_recipe::configuration_below(Path::new("/run/x"), Path::new("/run/x/h")),
        "h/.claude",
        "the directory is the recipe's, below the run's home"
    );
}

/// The JSON the entry writes into the agent's state file in the cases below.
fn written_state() -> serde_json::Value {
    serde_json::json!({ "hasCompletedOnboarding": true, "theme": "dark", "nested": { "a": 1 } })
}

/// The agent's start-up code adds `firstStartTime`, `firstStartVersion`, `machineID` and `userID`
/// to its state file, each alone or all four together: the file still holds what the entry wrote.
#[test]
fn gateway_claude_first_start_accepts_the_keys_the_agents_start_up_code_adds_to_its_state_file() {
    let names = ["firstStartTime", "firstStartVersion", "machineID", "userID"];
    for name in names {
        let mut now = written_state();
        now[name] = serde_json::json!("made up");
        let kept = claude_recipe::written_keys_are_kept(&written_state(), &now, "");
        assert!(
            kept.is_ok(),
            "the key {name} is one of the agent's own additions: {kept:?}"
        );
    }
    let mut now = written_state();
    for name in names {
        now[name] = serde_json::json!("made up");
    }
    let kept = claude_recipe::written_keys_are_kept(&written_state(), &now, "");
    assert!(
        kept.is_ok(),
        "the four keys added together are the agent's own additions: {kept:?}"
    );
}

/// Any other key added to the state file, at the top or below a key the entry wrote, is refused
/// with its path.
#[test]
fn gateway_claude_first_start_refuses_a_key_added_to_the_state_file_that_is_not_the_agents_own() {
    let mut at_the_top = written_state();
    at_the_top["mcpServers"] = serde_json::json!({});
    let refused = claude_recipe::written_keys_are_kept(&written_state(), &at_the_top, "");
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|why| why.contains(".mcpServers")),
        "a key added at the top is refused with its path: {refused:?}"
    );
    let mut below = written_state();
    below["nested"]["env"] = serde_json::json!("x");
    let refused = claude_recipe::written_keys_are_kept(&written_state(), &below, "");
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|why| why.contains(".nested.env")),
        "a key added below a key the entry wrote is refused with its path: {refused:?}"
    );
}

/// A value the entry wrote that is not the same any more is refused with its path, at the top and
/// below a key.
#[test]
fn gateway_claude_first_start_refuses_a_value_of_the_state_file_that_changed() {
    let mut at_the_top = written_state();
    at_the_top["theme"] = serde_json::json!("light");
    let refused = claude_recipe::written_keys_are_kept(&written_state(), &at_the_top, "");
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|why| why.contains(".theme")),
        "a changed value at the top is refused with its path: {refused:?}"
    );
    let mut below = written_state();
    below["nested"]["a"] = serde_json::json!(2);
    let refused = claude_recipe::written_keys_are_kept(&written_state(), &below, "");
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|why| why.contains(".nested.a")),
        "a changed value below a key is refused with its path: {refused:?}"
    );
}

/// A key the entry wrote that is gone from the state file is refused with its path.
#[test]
fn gateway_claude_first_start_refuses_a_key_of_the_state_file_that_is_gone() {
    let mut now = written_state();
    now.as_object_mut()
        .expect("an object")
        .remove("hasCompletedOnboarding");
    let refused = claude_recipe::written_keys_are_kept(&written_state(), &now, "");
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|why| why.contains(".hasCompletedOnboarding")),
        "a key that was written and is gone is refused with its path: {refused:?}"
    );
}
