//! The build under test, as the harness describes it, and the inputs a part reads.
//!
//! The harness takes each build's entry from the plugin repository's build list, makes its paths
//! absolute for the machine it runs on, checks the pinned file's digest, and writes the result to
//! the file [`crate::BUILD_VARIABLE`] names. Nothing here fetches or installs a build.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_protocol::hostinfo::configuration::{host_owns_variable, platform_variable_name};
use serde::Deserialize;

use crate::{BUILD_VARIABLE, GENERATION_VARIABLE, REQUIRE_VARIABLE, RESULT_VARIABLE};

/// One input typed at the agent and the text its screen shows once the input arrived.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keys {
    /// What is typed, as text; escape sequences are written as JSON escapes.
    pub input: String,
    /// Text the agent's screen shows once the input arrived, and did not show before it.
    pub shows: String,
}

/// How the agent reaches the composer a person types a prompt into, without an account.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Composer {
    /// Inputs typed first, in order, each waited on by its screen text, such as accepting a
    /// folder-trust dialog.
    pub prepare: Vec<Keys>,
}

/// A process the agent's terminal route starts first, in a session of its own.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// Its arguments after the command, with `{port}` where the run's loopback port goes.
    pub arguments: Vec<String>,
    /// Text its terminal shows once it serves.
    pub ready: String,
    /// A path the server answers with status 200 once it serves requests, which can be later than
    /// the text says so.
    #[serde(default)]
    pub health: Option<String>,
}

/// Whose home an agent runs with in the parts that need its login.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountHome {
    /// The run's own, so none of the person's agent directories changes: the login is a keychain
    /// item the run's home may search, or a variable.
    Run,
    /// The person's, where the agent keeps its login in files of its own.
    Person,
}

/// A permission dialog the agent raises before it runs a command, and the keys that answer it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    /// Text the dialog shows.
    pub shows: String,
    /// What allows the command once.
    pub allow: String,
    /// What refuses the command, and nothing more: the agent keeps no rule from it.
    pub deny: String,
    /// What the dialog shows before a command on the command's own line, where it shows one, such
    /// as `$ `. The part answers a dialog only when one line of it is the part's command, whole,
    /// after this, and, where this is named, no other line starts with it.
    #[serde(default)]
    pub command_line: Option<String>,
    /// Text on the dialog's first choice, which follows the command: where it is named, every line
    /// between the part's command and it must be blank, so a command that goes on past the part's,
    /// on a line of its own or after a blank one, is not taken for the part's.
    #[serde(default)]
    pub options_start: Option<String>,
    /// Texts the agent's other permission dialogs show, such as for file edits, network access,
    /// further permissions or input to a running command: none is ever allowed, each is refused.
    #[serde(default)]
    pub others: Vec<String>,
    /// What refuses any of the agent's permission dialogs without the agent keeping a rule from
    /// it, where [`Approval::deny`] would not in every one of them; [`Approval::deny`] otherwise.
    #[serde(default)]
    pub refuse: Option<String>,
    /// Whether the command stands in a box of its own: the rows just above and below it hold nothing
    /// but the box's border, so a command that goes on in the same box, above or below, is refused.
    #[serde(default)]
    pub boxed: bool,
    /// The text of the dialog's first row, where the agent shows the dialog over its conversation,
    /// which can show the pending call on a line that reads as the dialog's own command line.
    #[serde(default)]
    pub title: Option<String>,
    /// Whether the part's command names its log relative to the folder the agent works in, since
    /// the folder's absolute path does not fit one line of the dialog; the part then answers only
    /// when the agent's own record of the request names the command and the run's folder.
    #[serde(default)]
    pub relative_log: bool,
    /// How the conversation file records a request for approval, where it does: the part answers
    /// only when the record of the request still pending names its command and folder.
    #[serde(default)]
    pub request: Option<RequestRecord>,
    /// How the conversation file records the calls of the tool that runs commands, where it does
    /// so after the call: once the part has answered, every command the record holds for the
    /// tool must be the part's own, whole, and the part's command among them.
    #[serde(default)]
    pub recorded: Option<RecordedCalls>,
}

/// The lines of a conversation file that record a request for approval and its answer, as the
/// agent writes them: the request is JSON with a `kind` of `approval`, an `id`, a `toolCallId` and
/// a `request` holding the tool's name and `display.command` and `display.cwd`; its answer is a
/// line with the same `id`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRecord {
    /// What marks the line of a request.
    pub line: String,
    /// What marks the line that answers one.
    pub resolved_line: String,
    /// The tool whose request it is: the one that runs the part's command.
    pub tool: String,
}

/// How the conversation file records the calls of the tool that runs commands, where it does so
/// after the call, with the command as the tool received it: a line holds a list of calls, and each
/// call names its tool and its arguments.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedCalls {
    /// The member of a line that lists the calls it records.
    pub member: String,
    /// The tool's name, in a call's `name`: the one that runs the part's command.
    pub tool: String,
    /// The member of a call's `args` that holds the command.
    pub command: String,
}

/// The characters an agent draws the sides of a dialog with: not text of the dialog's rows.
const FRAME: [char; 3] = ['│', '┃', '║'];

/// A row with one level of frame taken off each side, and the spaces beside it: `│ ╭──╮ │` is
/// `╭──╮`, and `│ │ echo a │ │` is `│ echo a │`. A character of the row's own text that is the
/// frame's kind stays unless it is the one at the edge.
fn peeled(row: &str) -> &str {
    let row = row.trim();
    let row = row.strip_prefix(FRAME).unwrap_or(row);
    let row = row.strip_suffix(FRAME).unwrap_or(row);
    row.trim()
}

/// Whether `row`, with one level of frame off, is exactly a box's border: `open`, one or more `─`,
/// `close`, and nothing else.
fn is_border(row: &str, open: char, close: char) -> bool {
    let row = peeled(row);
    row.strip_prefix(open)
        .and_then(|rest| rest.strip_suffix(close))
        .is_some_and(|middle| {
            !middle.is_empty() && middle.chars().all(|character| character == '─')
        })
}

/// A row of a dialog without the frame an agent draws around it, and without the spaces beside it:
/// `│ │ echo a │ │` is `echo a`.
fn unframed(row: &str) -> &str {
    row.trim_matches(|character: char| character.is_whitespace() || FRAME.contains(&character))
}

impl Approval {
    /// The key that refuses any dialog the part did not ask for.
    #[must_use]
    pub fn refusal(&self) -> &str {
        self.refuse.as_deref().unwrap_or(&self.deny)
    }

    /// Whether the dialog on `rows` asks to run `command` and nothing else, as
    /// [`Approval::command_line`] says the dialog shows a command; says why not otherwise.
    ///
    /// # Errors
    ///
    /// Returns what the dialog shows in place of the command alone.
    pub fn names_only(&self, rows: &[String], command: &str) -> Result<(), String> {
        let prefix = self.command_line.as_deref().unwrap_or("");
        let wanted = format!("{prefix}{command}");
        // Where the dialog has a title row, the rows above it are the conversation the dialog sits
        // over, not the dialog. The title must be on one row alone: a second row that holds it, a
        // line of a command, would cut the dialog where a command could be hidden above the cut.
        let rows = match &self.title {
            Some(title) => {
                let titled: Vec<usize> = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.contains(title.as_str()))
                    .map(|(index, _)| index)
                    .collect();
                match titled.as_slice() {
                    [at] => &rows[*at..],
                    [] => return Err(format!("the dialog shows no {title:?}")),
                    several => {
                        return Err(format!(
                            "{} rows hold the dialog's title {title:?}, so the dialog cannot be \
                             told from what repeats it",
                            several.len()
                        ));
                    }
                }
            }
            None => rows,
        };
        let at: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                // A command in a box of its own is in two frames, the dialog's and the box's, and
                // each is taken off once, so the command's own edge characters are kept.
                let shown = if self.boxed {
                    peeled(peeled(row))
                } else {
                    unframed(row)
                };
                shown == wanted.trim()
            })
            .map(|(index, _)| index)
            .collect();
        let [line] = at.as_slice() else {
            return Err(format!(
                "the dialog shows the part's command on {} lines of its own, not one",
                at.len()
            ));
        };
        // A command in a box of its own has the box's top border, and nothing else, on the row above
        // it and its bottom border on the row below, so nothing else is in the box.
        let mut after_box = line + 1;
        if self.boxed {
            let above = line.checked_sub(1).and_then(|index| rows.get(index));
            let below = rows.get(line + 1);
            if !above.is_some_and(|row| is_border(row, '╭', '╮'))
                || !below.is_some_and(|row| is_border(row, '╰', '╯'))
            {
                return Err("the command is not alone in its box".to_owned());
            }
            after_box = line + 2;
        }
        if let Some(prefix) = &self.command_line {
            let others = rows
                .iter()
                .enumerate()
                .filter(|(index, row)| index != line && unframed(row).starts_with(prefix.trim()))
                .count();
            if others > 0 {
                return Err(format!("the dialog shows {others} other command line(s)"));
            }
        }
        if let Some(start) = &self.options_start {
            let after = &rows[after_box..];
            let Some(end) = after.iter().position(|row| row.contains(start.as_str())) else {
                return Err(format!(
                    "the dialog shows no {start:?} after the part's command"
                ));
            };
            if after[..end].iter().any(|row| !unframed(row).is_empty()) {
                return Err("the dialog shows more than the part's command".to_owned());
            }
        }
        Ok(())
    }
}

/// How an agent is kept from updating itself or installing a package of its own accord in the parts
/// that give it the network: the entry names each switch, and the harness requires it in what the
/// entry gives the agent, since an install that ran would change or need what is outside the run's
/// own directory.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "switch", rename_all = "snake_case", deny_unknown_fields)]
pub enum InstallSwitch {
    /// A variable the agent's session is given, with the value that switches it off.
    Variable {
        /// The variable's name.
        name: String,
        /// Its value.
        value: String,
    },
    /// An argument the agent is started with, whole.
    Argument {
        /// The argument.
        text: String,
    },
    /// Text a file of the agent's configuration directory holds.
    File {
        /// The file, relative to the directory.
        path: String,
        /// The text.
        contains: String,
    },
}

/// Whether each of `switches` is in what the agent is given, `variables`, `arguments` and `files`
/// of its configuration directory; says which is not. At least one switch must be named.
///
/// # Errors
///
/// Returns the first switch the entry names and does not give, or that none is named.
pub fn installs_off(
    switches: &[InstallSwitch],
    variables: &BTreeMap<String, String>,
    arguments: &[String],
    files: &BTreeMap<String, String>,
) -> Result<(), String> {
    if switches.is_empty() {
        return Err(
            "the entry names no switch that stops the agent's updates and installs".to_owned(),
        );
    }
    for switch in switches {
        let given = match switch {
            InstallSwitch::Variable { name, value } => variables.get(name) == Some(value),
            InstallSwitch::Argument { text } => arguments.contains(text),
            InstallSwitch::File { path, contains } => files
                .get(path)
                .is_some_and(|text| text.contains(contains.as_str())),
        };
        if !given {
            return Err(format!(
                "the agent's updates and installs are not switched off: {}",
                match switch {
                    InstallSwitch::Variable { name, value } => format!("{name}={value} is not set"),
                    InstallSwitch::Argument { text } => format!("{text:?} is not an argument"),
                    InstallSwitch::File { path, contains } =>
                        format!("{path} does not hold {contains:?}"),
                }
            ));
        }
    }
    Ok(())
}

/// A command the agent answers without calling a model, and what its answer must hold and must not
/// hold: whether its login holds, or that it loads nothing of the person's own.
///
/// Where the arguments hold `{stub}`, it is the address of a stub on this machine that stands in for
/// the vendor's model service: the command sends the agent's first request there, the stub keeps
/// only the names of the tools the request offers and answers it with an error, and those names,
/// one per line, are the answer. No model is called and no login is sent.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    /// The arguments typed after the command, before the account's switches.
    pub arguments: Vec<String>,
    /// Texts the answer holds, each of them, spaces aside.
    #[serde(default)]
    pub shows: Vec<String>,
    /// Lines the answer holds, each a whole line, with every run of spaces read as one space.
    #[serde(default)]
    pub lines: Vec<String>,
    /// Texts the answer must not hold, compared without regard to case; `{servers}` stands for
    /// each server the person's configuration names.
    #[serde(default)]
    pub lacks: Vec<String>,
    /// Where the answer is JSON: the one block of it the part accepts although it holds some of
    /// `lacks`, a file of the person's own the agent always reads.
    #[serde(default)]
    pub accepted: Option<Accepted>,
    /// Where the answer is JSON, [`Probe::shows`] is looked for only in its strings that begin
    /// with this: the block that states what the texts say.
    #[serde(default)]
    pub shows_within: Option<String>,
}

/// The one block of a JSON answer a probe accepts: exactly one of its strings begins with
/// `starts`, and that string holds the file `file` of the person's home, whole. Everything else in
/// the answer, and what that string holds besides the file, is still searched.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accepted {
    /// What the block begins with.
    pub starts: String,
    /// The file it carries, relative to the person's home.
    pub file: String,
}

impl Probe {
    /// Whether the answer `text` holds each of [`Probe::shows`], spaces aside (only in the strings
    /// that begin with [`Probe::shows_within`], where it names them), each of [`Probe::lines`]
    /// whole, runs of spaces read as one, and none of [`Probe::lacks`], compared without regard to
    /// case, `{servers}` standing for each of `servers`. Where [`Probe::accepted`] names a block,
    /// exactly one string of the JSON answer begins with it and holds `accepted`, the person's file
    /// it carries, whole; that file's text is the only part of the answer not searched. Says only
    /// which text was found or missed, never the answer.
    ///
    /// # Errors
    ///
    /// Returns the first text the answer misses or holds against the probe.
    pub fn check(
        &self,
        text: &str,
        servers: &[String],
        accepted: Option<&str>,
    ) -> Result<(), String> {
        let squeeze = |text: &str| -> String {
            text.chars()
                .filter(|character| !character.is_whitespace())
                .collect()
        };
        let json = if self.accepted.is_some() || self.shows_within.is_some() {
            Some(
                serde_json::from_str::<serde_json::Value>(text)
                    .map_err(|error| format!("its answer is not JSON: {error}"))?,
            )
        } else {
            None
        };
        let strings = json.as_ref().map(strings_of).unwrap_or_default();
        let shown = match &self.shows_within {
            Some(within) => {
                let blocks: Vec<&String> = strings
                    .iter()
                    .filter(|string| string.starts_with(within.as_str()))
                    .collect();
                if blocks.is_empty() {
                    return Err(format!("it has no block that begins with {within:?}"));
                }
                blocks
                    .iter()
                    .map(|block| squeeze(block))
                    .collect::<String>()
            }
            None => squeeze(text),
        };
        for wanted in &self.shows {
            let wanted = squeeze(wanted);
            if !shown.contains(&wanted) {
                return Err(format!("it does not say {wanted:?}"));
            }
        }
        let one_spaced = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
        let lines: Vec<String> = text.lines().map(one_spaced).collect();
        for wanted in &self.lines {
            let wanted = one_spaced(wanted);
            if !lines.contains(&wanted) {
                return Err(format!("it has no line {wanted:?}"));
            }
        }
        let lacks: Vec<String> = self
            .lacks
            .iter()
            .flat_map(|lack| {
                if lack == "{servers}" {
                    servers.to_vec()
                } else {
                    vec![lack.clone()]
                }
            })
            .map(|lack| lack.to_lowercase())
            .collect();
        let searched: Vec<String> = match &self.accepted {
            Some(block) => {
                let file = accepted.ok_or_else(|| {
                    format!(
                        "the file the accepted block carries, ~/{}, was not read",
                        block.file
                    )
                })?;
                let starting: Vec<&String> = strings
                    .iter()
                    .filter(|string| string.starts_with(block.starts.as_str()))
                    .collect();
                let [only] = starting.as_slice() else {
                    return Err(format!(
                        "{} blocks begin with {:?}, where exactly one may",
                        starting.len(),
                        block.starts
                    ));
                };
                if file.trim().is_empty() || !only.contains(file.trim()) {
                    return Err(format!(
                        "the block that begins with {:?} does not carry ~/{} whole",
                        block.starts, block.file
                    ));
                }
                strings
                    .iter()
                    .map(|string| {
                        if std::ptr::eq(string, *only) {
                            string.replacen(file.trim(), "", 1).to_lowercase()
                        } else {
                            string.to_lowercase()
                        }
                    })
                    .collect()
            }
            None => vec![text.to_lowercase()],
        };
        for lack in &lacks {
            if searched.iter().any(|string| string.contains(lack.as_str())) {
                return Err(format!("it holds {lack:?}"));
            }
        }
        Ok(())
    }
}

/// Every string a JSON value holds, at any depth, the names of its members aside, in order.
fn strings_of(value: &serde_json::Value) -> Vec<String> {
    let mut strings = Vec::new();
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            serde_json::Value::String(string) => strings.push(string.clone()),
            serde_json::Value::Array(items) => pending.extend(items.iter().rev()),
            serde_json::Value::Object(members) => pending.extend(members.values().rev()),
            _ => {}
        }
    }
    strings
}

/// Where the person's own configuration names the servers the agent would start, each of which
/// the part switches off by name: the file, relative to the person's home, the table whose
/// sections name them, and the words that switch one off, with `{name}` for its name.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSwitches {
    /// The configuration file.
    pub file: String,
    /// The table whose sections each name a server.
    pub table: String,
    /// The words that switch one server off.
    pub switch: Vec<String>,
}

impl ServerSwitches {
    /// The servers a configuration file's `text` names: each section header `[<table>.<name>...]`,
    /// the name quoted or bare, once each, in the order they first appear.
    #[must_use]
    pub fn names_in(&self, text: &str) -> Vec<String> {
        let prefix = format!("[{}.", self.table);
        let mut names = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix(&prefix) else {
                continue;
            };
            let name: String = if let Some(quoted) = rest.strip_prefix('"') {
                quoted
                    .chars()
                    .take_while(|character| *character != '"')
                    .collect()
            } else {
                rest.chars()
                    .take_while(|character| {
                        character.is_ascii_alphanumeric() || "_-".contains(*character)
                    })
                    .collect()
            };
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }
}

/// Each of `entries`, and where one has `{date}`, one for each of `dates` in its place.
#[must_use]
pub fn with_dates(entries: &[String], dates: &[String]) -> Vec<String> {
    entries
        .iter()
        .flat_map(|entry| {
            if entry.contains("{date}") {
                dates
                    .iter()
                    .map(|date| entry.replace("{date}", date))
                    .collect()
            } else {
                vec![entry.clone()]
            }
        })
        .collect()
}

/// A directory of the run's own the agent keeps its configuration, history and conversations in,
/// where it runs with the person's home: the variable that names it, and the files its vendor's
/// first-run steps leave there.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigDirectory {
    /// The variable the agent reads the directory from.
    pub variable: String,
    /// Files written into it before the agent starts, by path relative to it.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// How the agent is confined for the parts that use the person's login, where it keeps its data in
/// a directory shared with their own sessions: a sandbox its processes cannot leave, whose only
/// way out is the run's proxy; a record that trusts the run's folder; a project file that switches
/// the person's servers off; and checks of the files it shares with them (see
/// [`crate::confine`]).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confinement {
    /// The committed sandbox profile, as an absolute path the harness fills in.
    pub profile: PathBuf,
    /// The agent's data directory in the person's home, relative to it.
    pub data: String,
    /// The variable that names the data directory for the agent; its home stays the run's.
    pub variable: String,
    /// The hosts the run's proxy relays to, on port 443.
    pub hosts: Vec<String>,
    /// The variables given the proxy's address.
    pub proxy_variables: Vec<String>,
    /// The table of the configuration that names the login the agent uses.
    pub provider: String,
    /// Where the person's servers are named and where the project's file that switches them off
    /// goes.
    pub servers: ProjectServers,
    /// The command that starts a fresh conversation without a request to the model, and the text the
    /// agent shows once it has: sent after the checks, so their shell lines are not in the
    /// conversation the part's turns are in.
    #[serde(default)]
    pub new_session: Option<Keys>,
    /// The names the agent's processes go by in the process table, in either of its columns (the
    /// program's own name, and the title the agent gives itself): a process of the person's with
    /// one of them is another writer of the data directory.
    pub process_names: Vec<String>,
    /// The tools the agent's own default policy approves without asking, recorded with the run.
    pub unasked_tools: Vec<String>,
    /// Paths in the data directory whose rewrite is only reported, relative to it: the agent's
    /// own upkeep files, which change whenever it runs.
    pub reported: Vec<String>,
    /// How the requests the agent makes to its provider for a conversation's title, which are
    /// requests to a model and no turn of the part's, are counted.
    pub title_requests: TitleRequests,
    /// What the part's checks do not cover, in the words a record states it in, as conditions of
    /// the result.
    pub residuals: Vec<String>,
}

/// Where an agent shows that it asked its provider for a conversation's title.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitleRequests {
    /// The words a line of a conversation's own log holds for a request that went out and failed.
    pub log_mark: String,
    /// The files of that log and its rotations, relative to each conversation's directory.
    pub logs: Vec<String>,
    /// The file of each conversation that records its title, relative to the conversation's directory.
    pub state_file: String,
    /// The member of that file that says how the title was made.
    pub state_key: String,
    /// What the member holds for a title the agent got by a request.
    pub state_value: String,
}

impl Confinement {
    /// Why the paths the build list names in the data directory are not safe, where they are not:
    /// each must lie inside the directory and none may hold a credential. The paths whose rewrite
    /// is only reported are recorded by their size, time and digest alone, and the files of each
    /// conversation that are read for a word or a member lie inside it.
    ///
    /// # Errors
    ///
    /// Returns the first path that is absolute, climbs out of the directory, is the directory
    /// itself, or lies in or holds a credential's directory.
    pub fn check_paths(&self) -> Result<(), String> {
        let titles = &self.title_requests;
        for path in self
            .reported
            .iter()
            .chain(&titles.logs)
            .chain(std::iter::once(&titles.state_file))
        {
            let parts: Vec<&str> = path.split('/').collect();
            if path.is_empty()
                || path.starts_with('/')
                || parts
                    .iter()
                    .any(|part| part.is_empty() || *part == "." || *part == "..")
            {
                return Err(format!(
                    "the path {path:?} is not a path inside the data directory"
                ));
            }
            if matches!(parts[0], "credentials" | "oauth") {
                return Err(format!(
                    "the path {path:?} lies where the agent keeps a credential"
                ));
            }
        }
        Ok(())
    }
}

/// Where the agent reads its servers and how a project switches each off.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectServers {
    /// The person's file that names them, relative to the data directory.
    pub source: String,
    /// The member of it that holds them.
    pub member: String,
    /// The project's file, relative to the working directory.
    pub file: String,
    /// What each server is given there.
    pub entry: serde_json::Value,
}

/// Where an agent that keeps its conversations in a database has them read from: the database, and
/// the `SELECT` that returns each line of each conversation. The query returns two columns, a
/// conversation's identifier and one line of JSON, in the order the lines are to be read: a line
/// stands where the fact it records became true.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mirror {
    /// The database, relative to the home the agent runs with.
    pub database: String,
    /// The query.
    pub query: String,
}

/// The switch that makes the agent ignore every server of its configuration but the ones a command
/// line names. The bridge's server is one of its configuration's, so with the switch the agent
/// ignores it.
const STRICT_MCP_CONFIG: &str = "--strict-mcp-config";

/// Whether `word` is the switch of [`STRICT_MCP_CONFIG`], alone or with a value after an `=`.
fn is_strict_mcp_config(word: &str) -> bool {
    word == STRICT_MCP_CONFIG
        || word
            .strip_prefix(STRICT_MCP_CONFIG)
            .is_some_and(|rest| rest.starts_with('='))
}

/// A step of a real leg before the agent's first start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The entry's isolation probes run.
    Probes,
    /// The host applies the recipe of the package's native bridge.
    Recipe,
}

/// How the agent is run while the host's native bridge is in place, where a package installs one.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Integrated {
    /// The arguments the agent is given in these parts while the bridge is in place, in place of
    /// [`Account::arguments`]: the entry restates the ones it keeps, and the one that makes the
    /// agent ignore the bridge's server is not among them.
    pub arguments: Vec<String>,
    /// The switches the agent is given in these parts while the bridge is in place, after
    /// [`Integrated::arguments`] and on every probe, in place of [`Account::switches`]: the one
    /// that makes the agent ignore the bridge's server is not among them.
    pub switches: Vec<String>,
    /// The commands that say, without calling a model, that with the bridge in place the agent
    /// loads its server and nothing of the person's own.
    pub isolated: Vec<Probe>,
    /// Whether [`Account::isolated`] runs before the host applies the recipe: a probe that lists
    /// the agent's servers may start each of them, and the bridge's is the forwarder.
    pub probes_before_the_recipe: bool,
}

impl Integrated {
    /// The order the entry gives the two steps in.
    #[must_use]
    pub const fn order(&self) -> [Step; 2] {
        if self.probes_before_the_recipe {
            [Step::Probes, Step::Recipe]
        } else {
            [Step::Recipe, Step::Probes]
        }
    }
}

/// How the parts that need the person's vendor login run the agent. Nothing here is a credential:
/// a login is named by its kind and where it lives, and a variable by its name.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// The login's kind, as the record names it, such as `vendor subscription login`.
    pub login: String,
    /// Where the login lives, by kind, such as `login keychain item`.
    pub stored: String,
    /// Whose home the agent runs with.
    pub home: AccountHome,
    /// Whether the login is an item of the person's login keychain: a run's home searches that
    /// keychain, borrowed, and the run never creates or deletes a keychain for it; and the agent's
    /// sessions run in the person's desktop, as a person's own do, since a headless session reads
    /// the keychain as one it may not ask to unlock.
    #[serde(default)]
    pub login_keychain: bool,
    /// The variable the login is, where it is one: the harness hands its value over on a pipe.
    #[serde(default)]
    pub variable: Option<String>,
    /// Arguments typed after the command in these parts, such as a model.
    #[serde(default)]
    pub arguments: Vec<String>,
    /// The command that says whether the login holds, where the agent has one. Where it has none,
    /// a part learns it from whether the agent reaches its composer and from `signed_out`.
    #[serde(default)]
    pub status: Option<Probe>,
    /// The commands that say, without calling a model, that the agent loads nothing of the
    /// person's own: no server, hook, plugin or skill.
    #[serde(default)]
    pub isolated: Vec<Probe>,
    /// Switches the agent's configuration is given in these parts, after its arguments, and on
    /// every probe: `{work}` is the working directory.
    #[serde(default)]
    pub switches: Vec<String>,
    /// Where the person's configuration names servers, each of which is switched off by name.
    #[serde(default)]
    pub server_switches: Option<ServerSwitches>,
    /// Files of the person's home the agent's own use may change, such as a login it refreshes:
    /// whether each changed is recorded, and nothing stops on it.
    #[serde(default)]
    pub recorded: Vec<String>,
    /// Files of the person's home, relative to it, that the agent and the person's other programs
    /// only append lines to, and that the part watches as it watches [`Account::append_only`], whose
    /// every writer also locks the file for each line: after the part, under that lock, the lines
    /// appended since it started that hold its mark or the run's directory, the part's own, are
    /// removed, and counted.
    #[serde(default)]
    pub line_files: Vec<String>,
    /// Files of the person's home, relative to it, that the agent and the person's other programs
    /// only append lines to: a line that was there before the part changing or going stops the
    /// agent; the lines appended since are recorded, each with whether it holds the part's mark or
    /// the run's directory, and left as they are.
    #[serde(default)]
    pub append_only: Vec<String>,
    /// Where the conversations are read from where the agent keeps them in a database, in files of
    /// JSON lines the part writes of its own from it: `conversations` is then not used, and the
    /// agent runs with the run's own home.
    #[serde(default)]
    pub mirror: Option<Mirror>,
    /// How many separate presses of the interrupt key the agent asks for: its first press arms the
    /// interrupt and says so, and the next ends the turn. Both in one write do nothing.
    #[serde(default = "one_press")]
    pub interrupt_presses: u32,
    /// The member of the first line of a conversation file that holds the conversation's
    /// identifier, where the file's own name does not.
    #[serde(default)]
    pub conversation_id_member: Option<String>,
    /// The key that queues a prompt behind a running turn, where it is not the submit key.
    #[serde(default)]
    pub queue_key: Option<String>,
    /// The key that joins a prompt already queued to the running turn, where steering is a second
    /// step: the prompt is entered first, and this is sent once `steer_ready` shows.
    #[serde(default)]
    pub steer_key: Option<String>,
    /// Text the screen shows once a prompt waits and `steer_key` would steer it.
    #[serde(default)]
    pub steer_ready: Option<String>,
    /// What marks the line of a conversation file that records a steering prompt, where it is not a
    /// prompt line.
    #[serde(default)]
    pub steer_line: Option<String>,
    /// How the agent is confined, where it keeps its data in a directory the person's own sessions
    /// share.
    #[serde(default)]
    pub confinement: Option<Confinement>,
    /// Whether a part stops once the agent is up and the checks that precede its first turn have
    /// passed, and starts none: to see what a start shows before any turn is charged.
    #[serde(default)]
    pub stop_before_turns: bool,
    /// Files that would load the person's own settings, hooks or servers into the agent, none of
    /// which may exist before it starts: `{config}` names the configuration directory of the run's
    /// own and `{work}` the working directory. Every name is printable ASCII, and no part is
    /// empty, `.` or `..`. A path begins with one placeholder (`{config}`, `{work}`, `{home}`,
    /// `{person}` or `{ancestors}`) and holds none after it, or begins with `/` and then may hold
    /// the account's name, `{user}`, as a whole part, as the live
    /// `/Library/Managed Preferences/{user}/` files do. `{config}` alone is no path: the run always
    /// makes that directory. A path below the configuration directory is spelled `{config}/` and its
    /// names: `absent_paths_under` stops the run for any other spelling.
    #[serde(default)]
    pub absent: Vec<String>,
    /// Files below the run's configuration directory that the agent's own use writes beside what
    /// the harness put there, such as its records of a session. Each is `{config}/` and a path
    /// whose parts are names, a lone `*` for any one name, and a last `**` for every file below
    /// its directory ([`Account::allowed_below_config`]). None begins with a wildcard, and none
    /// names a file that must stay absent, a settings file or the `rules` directory, or a file
    /// below one. Every name is printable ASCII, and names that differ only in letter case are one
    /// name.
    #[serde(default)]
    pub allowed: Vec<String>,
    /// How the agent is run while a native bridge is in place: required of a real leg whose package
    /// installs one ([`Build::integrated_for`]).
    #[serde(default)]
    pub integrated: Option<Integrated>,
    /// The switches that stop the agent updating itself or installing a package of its own accord,
    /// each of which the entry must give the agent (`installs_are_off`).
    #[serde(default)]
    pub installs_off: Vec<InstallSwitch>,
    /// Where the agent keeps its configuration in these parts, where it is not the home.
    #[serde(default)]
    pub config_directory: Option<ConfigDirectory>,
    /// Variables the agent's session is given as they are, such as a switch that turns something
    /// of the person's off.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Variables of the person's own sessions and settings that would steer the agent's model or
    /// its account, or move its home, and that the agent's session must not export, each a name or
    /// a prefix that ends in `*`, but for the names the build list sets itself (`environment`,
    /// `variables` and the configuration directory's variable): the shell writes the names it
    /// exports before each prompt and before it runs a command line, and a part whose shell
    /// exports one of these does not start the agent, or does not go on with it.
    #[serde(default)]
    pub cleared: Vec<String>,
    /// The name of the login's keychain item, whose modification time says whether the agent
    /// rewrote it (a token refresh); its value is never read here.
    #[serde(default)]
    pub keychain_item: Option<String>,
    /// Files of the person's home, relative to it, that no part may change: a change stops the
    /// agent.
    #[serde(default)]
    pub guarded: Vec<String>,
    /// Files of the person's home that the person's own programs also write: a change that names
    /// the run's directory or the part's mark stops the agent, and any other is recorded.
    #[serde(default)]
    pub shared: Vec<String>,
    /// Text the agent shows when its login is missing, has expired or is refused.
    #[serde(default)]
    pub signed_out: Vec<String>,
    /// The budget these parts' turns are charged to: one per vendor login.
    pub budget: String,
    /// The most turns the budget allows.
    pub turns: u64,
    /// The agent's own directories in the person's home, relative to it, listed before and after
    /// each part that runs there. `{date}` is a local date as [`Account::conversations`] says. One
    /// that ends in `/*` is listed for the files directly in it, not for what its directories
    /// hold, which the list names on their own where a part writes there.
    #[serde(default)]
    pub directories: Vec<String>,
    /// Those of [`Account::directories`] whose files belong to one conversation or run each, such
    /// as the agent's conversation files: a file the part created there that holds its mark or the
    /// run's directory is the part's own and is removed. A file anywhere else, a database the
    /// person's own sessions share among them, is reported and never touched.
    #[serde(default)]
    pub removable: Vec<String>,
    /// Whether the agent stops at the first part after which a file it had in those directories
    /// was rewritten rather than appended to.
    #[serde(default)]
    pub stop_on_rewrite: bool,
    /// Where the agent keeps its conversations, relative to its configuration directory where it
    /// has one, and to the home it runs with otherwise. `{date}` is a local date as `YYYY/MM/DD`:
    /// the day the part starts, and the next, since a session started after midnight files under
    /// the day it starts.
    pub conversations: String,
    /// What marks the line of a conversation file that holds a prompt the person sent.
    pub prompt_line: String,
    /// Text the agent's first screen shows with the login.
    pub ready: String,
    /// Inputs typed first, each waited on by its screen text, to reach the composer.
    #[serde(default)]
    pub prepare: Vec<Keys>,
    /// Text the screen shows while the composer waits for a prompt; an agent that shows it while
    /// a turn runs too is taken to wait only once [`Account::busy`] is gone.
    pub composer: String,
    /// Texts the agent's screen shows while its start is still a draft: its composer is on the
    /// screen already, and what is typed at it is dropped or moved when the start ends. A text
    /// counts only in a row above the first row that shows [`Account::composer`], and then only as
    /// the whole row once the blanks and the frame (`│`, `┃`, `║`) beside it are cut off, or as a
    /// whole field of a row that starts and ends with the frame, with a blank or the frame at each
    /// side of it. A composer drawn while one of these counts is not yet one a prompt can be typed
    /// at. Empty where the agent shows no such draft; a part then types its first turn without
    /// waiting.
    #[serde(default)]
    pub draft: Vec<String>,
    /// What submits a prompt typed in the composer.
    pub submit: String,
    /// What empties the composer without submitting it.
    pub clear: String,
    /// What marks the line of a conversation file that holds one of the agent's replies.
    pub reply_line: String,
    /// Text the agent's screen shows at the start of each of its replies, and nowhere else, where
    /// it has such a mark. Where it has none, a part that must see a reply begin asks for one
    /// that begins with the part's code in upper case, which only the model writes.
    #[serde(default)]
    pub reply_mark: Option<String>,
    /// What marks the line of a conversation file that records the answer to a tool approval:
    /// the command's result, or its refusal.
    pub decision_line: String,
    /// What marks a tool call that asks for approval, where only some calls do: each of these
    /// texts, held once by a call record. Then only the calls that ask and have an answer, tied to
    /// them by the call's identifier (its `call_id`), count; where the list is empty, every line
    /// [`Account::decision_line`] marks is one answer.
    #[serde(default)]
    pub decision_calls: Vec<String>,
    /// What marks the line of a conversation file that records a tool call, one text for each kind
    /// of call record, where [`Account::decision_calls`] names what asks.
    #[serde(default)]
    pub call_lines: Vec<String>,
    /// What marks the line of a conversation file that records a prompt queued behind a running
    /// turn, where the agent writes one.
    #[serde(default)]
    pub queued_line: Option<String>,
    /// What marks the line of a conversation file that starts a turn, where the agent writes one:
    /// a prompt that waited for a turn starts one of its own, and a prompt that steered one joins
    /// it without another starting.
    #[serde(default)]
    pub turn_line: Option<String>,
    /// Text the screen shows while a turn runs. The composer waits for a prompt while the screen
    /// shows [`Account::composer`] and not this.
    pub busy: String,
    /// A slash command that calls no model and changes no conversation, and the text it shows.
    pub slash: Keys,
    /// The agent's own slash commands that a driver sends by what they do, each the text typed at
    /// the composer: `fork` copies the conversation into a thread of its own, `new` starts a new
    /// conversation, `quit` ends the agent. A driver sends one only once the agent's own list of
    /// commands names it on the screen.
    #[serde(default)]
    pub commands: BTreeMap<String, String>,
    /// What closes the slash command's screen; nothing, where it leaves none to close.
    #[serde(default)]
    pub dismiss: String,
    /// The key that interrupts a running turn, and the text the agent shows once it stopped.
    pub interrupt: Keys,
    /// Whether a prompt entered while a turn runs steers that turn, rather than waiting for it.
    #[serde(default)]
    pub steers: bool,
    /// The dialog the agent raises before it runs a shell command.
    pub approval: Approval,
    /// The arguments that resume a saved conversation as the agent's ordinary resume command does,
    /// with `{conversation}` for its identifier. The second-process part starts a second process
    /// with them on a conversation another process holds, and records whether the agent refuses,
    /// continues the conversation or starts one of its own from it.
    pub resume: Vec<String>,
    /// Texts the agent shows when it refuses to resume a conversation another process holds: its
    /// start then reaches no composer. A start that reaches no composer and shows none of these is
    /// an end, not a refusal, whether the shell's prompt is back below the typed command or the
    /// agent's process has ended; it fails parts 7 and 7f. One of these on the screen of an agent
    /// that has ended is still a refusal.
    #[serde(default)]
    pub resume_refused: Vec<String>,
    /// The arguments that start a conversation of its own from a saved one, with `{conversation}`
    /// for the saved one's identifier, where the agent has such a command: the part of its own
    /// that shows two executions from one saved history. Empty where it has none.
    #[serde(default)]
    pub fork: Vec<String>,
    /// How an image is given at the composer: `paste`, its absolute path as a terminal pastes it,
    /// or a template with `{path}`.
    pub image: String,
    /// What marks the line of a conversation file that records an image given to the agent: the
    /// part reads the image the agent received from the object that holds the end of the mark,
    /// whose bytes it holds as base64 text after `base64,` or as the text of its own `data` member.
    /// Without one, what the agent received is not read from its record.
    #[serde(default)]
    pub image_line: Option<String>,
}

/// One press of the interrupt key, unless the build list says more.
const fn one_press() -> u32 {
    1
}

/// The keys the newer build writes into its own configuration file when its terminal program first
/// starts, with the values it writes. Where the key `tui.screen_reader_detection_done` is absent,
/// `screen_reader::initialize` (`codex-rs/tui/src/screen_reader.rs` of Codex 0.156.1, called from
/// `startup_orchestration.rs` before the first screen) looks for a screen reader on the host and
/// writes the key, and `tui.animations = false` where it finds one; where the key is present, it
/// does neither. Codex 0.155.1, the pinned build, has no such code. The harness places these keys
/// with the file, so that the start writes nothing and the check that the file is as it was placed
/// stays exact.
///
/// When the pin moves to a build that writes the key, the pinned build's file needs it too. The
/// pinned 0.155.1 is not given a key it does not know.
pub const NEWER_BUILD_WRITES: [(&str, &str); 1] = [("tui.screen_reader_detection_done", "true")];

/// A newer build of the same application, installed beside the pinned one, for the upgrade case.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Newer {
    /// The version it is.
    pub version: String,
    /// Where it is installed: an absolute directory on the internal disk.
    pub prefix: PathBuf,
    /// The file the build's digest names, relative to the prefix: for a native build, the
    /// executable its processes map.
    pub pinned: String,
    /// That file's SHA-256, lower-case hexadecimal.
    pub sha256: String,
    /// Text its first screen shows.
    pub ready: String,
    /// The commands that say, with no model called and no login, that the newer build loads
    /// nothing of the person's own, as the account's own `isolated` say it of the pinned build;
    /// each is run with the newer build's own configuration directory ([`Account::newer_configuration`]).
    /// A newer build with none has no real arm.
    #[serde(default)]
    pub isolated: Vec<Probe>,
}

/// One action the package's manifest declares, as a part uses it: the declaration as the manifest
/// states it, read for its identifier, its effect, how it is carried out and its parameters.
#[derive(Clone, Debug, Deserialize)]
pub struct Action {
    /// The action's identifier.
    pub id: String,
    /// Its effect class, such as `observe` or `upstream.prompt`.
    pub effect: String,
    /// How it is carried out, with its `type`, such as `presentation`.
    pub implementation: serde_json::Value,
    /// Its parameter declarations, under `parameters`.
    #[serde(default)]
    pub parameters: serde_json::Value,
}

impl Action {
    /// Whether the host carries it out itself by redrawing the package's document: an
    /// observation.
    #[must_use]
    pub fn presentation(&self) -> bool {
        self.effect == "observe" && self.implementation["type"] == "presentation"
    }

    /// Whether it acts on the upstream agent.
    #[must_use]
    pub fn upstream(&self) -> bool {
        self.effect.starts_with("upstream.")
    }

    /// Parameters the declaration accepts: each text parameter `text`, each choice its first
    /// choice, so a refusal says something about the route and not about the parameters.
    #[must_use]
    pub fn well_formed(&self, text: &str) -> serde_json::Value {
        let mut parameters = serde_json::Map::new();
        for declared in self.parameters["parameters"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(name) = declared["name"].as_str() else {
                continue;
            };
            let kind = &declared["kind"];
            match kind["type"].as_str() {
                Some("text") => {
                    parameters.insert(name.to_owned(), serde_json::json!(text));
                }
                Some("choice") => {
                    if let Some(first) = kind["choices"][0]["id"].as_str() {
                        parameters.insert(name.to_owned(), serde_json::json!(first));
                    }
                }
                _ => {}
            }
        }
        serde_json::Value::Object(parameters)
    }
}

/// How a launch of the build reaches its pinned file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Launch {
    /// The agent's own process, the shell's child, maps the pinned executable.
    Native,
    /// The agent's own process is a runtime that starts a process mapping the pinned executable.
    Child,
    /// The agent's own process is a runtime whose first argument is the pinned script.
    Script,
    /// The agent's own process is a runtime that loads the code installed from the pinned wheel,
    /// which the harness compares with the wheel, with the launcher that names that installation's
    /// interpreter.
    Wheel,
}

/// What the build list says keeps an agent from loading or changing the person's own data before
/// and while it starts. An entry with an account gives its installs-off switches and its absent
/// files in the account; an entry with none gives them here.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Isolation {
    /// The directories and files of the person's home that the agent keeps its own data in, by path
    /// below the home.
    #[serde(default)]
    pub person_trees: Vec<String>,
    /// The switches that stop what the agent does when it starts: telemetry, project and external
    /// configuration, sharing and model-list fetches.
    #[serde(default)]
    pub startup: Vec<InstallSwitch>,
    /// For an entry with no account, the switches that stop the agent's updates and installs.
    #[serde(default)]
    pub installs_off: Vec<InstallSwitch>,
    /// For an entry with no account, the files that must be absent from the run's home and working
    /// folder before the agent starts.
    #[serde(default)]
    pub absent: Vec<String>,
}

/// The build under test.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// The connector package qualified against this build, as `publisher/plugin`.
    pub package: String,
    /// The actions the package's manifest declares.
    #[serde(default)]
    pub actions: Vec<Action>,
    /// The application, as the record names it.
    pub application: String,
    /// The version the package's table is pinned to.
    pub version: String,
    /// Where the build is installed: an absolute directory on the internal disk.
    pub prefix: PathBuf,
    /// The file whose SHA-256 the qualification pins, relative to the prefix: the executable of a
    /// native build, the script of one a runtime runs, the wheel of one a package manager installs.
    pub pinned: String,
    /// That file's SHA-256, lower-case hexadecimal, as the harness checked it.
    pub sha256: String,
    /// The command a person types, found through `bin` under the prefix.
    pub command: String,
    /// How a launch reaches the pinned file.
    pub launch: Launch,
    /// The arguments typed after it, with `{port}` where a server's loopback port goes. An explicit
    /// `null` is read as empty.
    #[serde(default, deserialize_with = "null_is_empty")]
    pub arguments: Vec<String>,
    /// The executables of the runtimes the build needs, such as `node`: each is linked into a
    /// directory of the run's own that the session searches after the build's `bin`, so the
    /// session's PATH names no directory another installation shares.
    #[serde(default)]
    pub runtime: Vec<PathBuf>,
    /// Variables the build is started with: its updater and telemetry switches. An explicit `null`
    /// is read as empty.
    #[serde(default, deserialize_with = "null_is_empty")]
    pub environment: BTreeMap<String, String>,
    /// Files written into the agent's home before it starts, by path relative to the home: the
    /// state a person's installation has after the vendor's own first-run steps, and never an
    /// account. An explicit `null` is read as empty.
    #[serde(default, deserialize_with = "null_is_empty")]
    pub home: BTreeMap<String, String>,
    /// Text the agent's first screen shows.
    pub ready: String,
    /// One input that changes the first screen and commits nothing.
    pub harmless: Keys,
    /// How it reaches its composer without an account, where it has one without one.
    #[serde(default)]
    pub composer: Option<Composer>,
    /// A server the terminal route starts first, where it has one.
    #[serde(default)]
    pub server: Option<Server>,
    /// Where the vendor keeps a conversation's transcript, relative to the home, with
    /// `{cwd_slug}` for the working directory with each `/` as `-` and `{session}` for its
    /// identifier.
    pub transcript: String,
    /// A newer build for the upgrade case, where one is named.
    #[serde(default)]
    pub newer: Option<Newer>,
    /// How the parts that need the person's vendor login run the agent, where the person approved
    /// one for it; why not, where not.
    #[serde(default)]
    pub account: Option<Account>,
    /// Why the parts that need a login do not run, where the build has no `account`.
    #[serde(default)]
    pub no_account: Option<String>,
    /// Why the upgrade part has no newer build, where the build has no `newer`.
    #[serde(default)]
    pub no_newer: Option<String>,
    /// What keeps the agent from loading or changing the person's own data, where the entry gives
    /// it; none for an entry that does not.
    #[serde(default)]
    pub isolation: Option<Isolation>,
    /// The fields the entry gives as missing, each by its dotted path (`account.turn_line`) with
    /// the reason no value was found. A field listed here is missing, and never empty. None where
    /// the entry has no `missing` member: a real start of a non-Codex entry refuses that, so a
    /// projection that drops the member fails closed. An explicit `null` is refused: where the
    /// member is given, it must be an object.
    #[serde(default, deserialize_with = "an_object_where_given")]
    pub missing: Option<BTreeMap<String, String>>,
}

/// Reads `missing` as an object where the member is there: an explicit `null` is refused, where a
/// derived reader would take it for an absent member.
fn an_object_where_given<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    BTreeMap::deserialize(deserializer).map(Some)
}

/// Reads a member that is absent or `null` as empty. An absent member is read as empty only where
/// `default` is also given.
fn null_is_empty<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// The paths below the configuration directory that no entry may allow: the agent reads its rules
/// from `rules` and its settings from the two settings files, so a file there is an input of the
/// agent and not a record that it wrote.
pub const NEVER_ALLOWED_BELOW_CONFIG: [&str; 3] = ["rules", "settings.json", "settings.local.json"];

/// Whether `first` and `second` are one name below the configuration directory: names that differ
/// only in letter case are, on every platform, since the volume a run lives on may ignore it. Names
/// are compared as `to_lowercase` maps them, with no Unicode normalisation, so two spellings of one
/// letter that a volume treats as one name are two names here.
#[must_use]
pub fn same_name(first: &str, second: &str) -> bool {
    first == second || first.to_lowercase() == second.to_lowercase()
}

/// Whether the pattern `pattern`, as the parts of an allowed file, names the path `path` or a file
/// below it: each part of `path` is the pattern's part at that place (a name that differs only in
/// letter case is the same name), or the pattern has a lone `*` there, or a last `**` covers
/// everything from there on.
pub(crate) fn pattern_reaches(pattern: &[&str], path: &[&str]) -> bool {
    for (index, part) in path.iter().enumerate() {
        match pattern.get(index) {
            Some(&"**") => return true,
            Some(&name) if name == "*" || same_name(name, part) => {}
            _ => return false,
        }
    }
    true
}

/// The placeholders that stand for a directory: an absent path may begin with one of them, as its
/// whole first part, and hold no placeholder after it.
const DIRECTORY_PLACEHOLDERS: [&str; 5] = ["config", "work", "home", "person", "ancestors"];

/// Whether the absent path `path` spells its placeholders as an entry may. A path that begins with
/// a placeholder begins with one of [`DIRECTORY_PLACEHOLDERS`], as its whole first part, and holds
/// no `{` or `}` after it. A path that begins with none may hold the account's name, `{user}`, as a
/// whole part, as the live entries' `/Library/Managed Preferences/{user}/` files do, and no other
/// placeholder. A placeholder anywhere else is refused: expanded, it can name a file below the
/// configuration directory that the literal comparison with the allowed files does not see.
fn absent_path_spelling(path: &str) -> Result<(), String> {
    let refused = || {
        Err(format!(
            "the absent path {path:?} holds a placeholder where it may not: a path may begin with \
             `{{config}}`, `{{work}}`, `{{home}}`, `{{person}}` or `{{ancestors}}`, and a path that \
             begins with none of them may hold `{{user}}` as a whole part, and nothing else is a \
             placeholder"
        ))
    };
    if let Some(after) = path.strip_prefix('{') {
        let Some((name, rest)) = after.split_once('}') else {
            return refused();
        };
        let whole = rest.is_empty() || rest.starts_with('/');
        if DIRECTORY_PLACEHOLDERS.contains(&name) && whole && !rest.contains(['{', '}']) {
            return Ok(());
        }
        return refused();
    }
    if path
        .split('/')
        .all(|part| part == "{user}" || !part.contains(['{', '}']))
    {
        Ok(())
    } else {
        refused()
    }
}

/// Whether `text` holds printable ASCII only, 0x20 to 0x7E. On a volume of the usual kinds two ASCII
/// names are one name only where they differ in letter case, which [`same_name`] sees; two other
/// names can be one by form alone (a composed letter and its decomposed form), which it does not.
fn is_printable_ascii(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_graphic() || byte == b' ')
}

/// Whether the absent path `path`, whose placeholders [`absent_path_spelling`] accepted, is a path
/// the harness looks at: it begins with `/` or with a directory placeholder (a relative path is
/// looked at from the test's own directory, not where the agent reads), it is not `{config}` alone
/// (the directory the run always makes), and none of its parts is empty, `.` or `..`.
fn absent_path_names(path: &str) -> Result<(), String> {
    let tail = if let Some(after) = path.strip_prefix('{') {
        if path == "{config}" {
            return Err(format!(
                "the absent path {path:?} is the configuration directory itself, which the run \
                 always makes"
            ));
        }
        // The spelling was read: a directory placeholder is the whole first part.
        after
            .split_once('}')
            .and_then(|(_, rest)| rest.strip_prefix('/'))
    } else if let Some(tail) = path.strip_prefix('/') {
        Some(tail)
    } else {
        return Err(format!(
            "the absent path {path:?} begins with neither `/` nor a directory placeholder"
        ));
    };
    if let Some(part) = tail.and_then(|tail| {
        tail.split('/')
            .find(|part| matches!(*part, "" | "." | ".."))
    }) {
        return Err(format!(
            "the absent path {path:?} holds {part:?}, and a part of an absent path is a name"
        ));
    }
    Ok(())
}

impl Account {
    /// The entry's allowed files as paths below the configuration directory, `{config}/` taken off.
    ///
    /// # Errors
    ///
    /// Returns the first name, of the absent paths and then of the allowed files, that is not
    /// printable ASCII (0x20 to 0x7E); the first absent path that holds a placeholder where it may
    /// not (one that begins with a placeholder holds one only as its whole first part, from
    /// `{config}`, `{work}`, `{home}`, `{person}` and `{ancestors}`, and a path that begins with `/`
    /// may hold `{user}` as a whole part and no other); the first absent path that begins with
    /// neither `/` nor a placeholder, that is `{config}` alone, or that holds an empty part, `.` or
    /// `..`; the first pattern that does not begin with `{config}/`, or that holds an empty part,
    /// `.` or `..`, a template, a `*` inside a name, or a `**` that is not the last part; one that
    /// begins with `*` or `**`; and one that names a path, or a file below a path, that
    /// [`NEVER_ALLOWED_BELOW_CONFIG`] holds or that the entry lists as absent below `{config}`, a
    /// name that differs only in letter case being the same name ([`same_name`]).
    pub fn allowed_below_config(&self) -> Result<Vec<String>, String> {
        let mut absent: Vec<&str> = Vec::new();
        for path in &self.absent {
            if !is_printable_ascii(path) {
                return Err(format!(
                    "the absent path {path:?} is not printable ASCII (0x20 to 0x7E)"
                ));
            }
            absent_path_spelling(path)?;
            absent_path_names(path)?;
            if let Some(rest) = path.strip_prefix("{config}/") {
                absent.push(rest);
            }
        }
        self.allowed
            .iter()
            .map(|pattern| {
                if !is_printable_ascii(pattern) {
                    return Err(format!(
                        "the allowed file {pattern:?} is not printable ASCII (0x20 to 0x7E)"
                    ));
                }
                let Some(below) = pattern.strip_prefix("{config}/") else {
                    return Err(format!(
                        "the allowed file {pattern:?} does not begin with `{{config}}/`"
                    ));
                };
                let parts: Vec<&str> = below.split('/').collect();
                for (index, part) in parts.iter().enumerate() {
                    let last = index + 1 == parts.len();
                    let fine = match *part {
                        "" | "." | ".." => false,
                        "**" => last,
                        "*" => true,
                        name => !name.contains(['*', '{', '}']),
                    };
                    if !fine {
                        return Err(format!(
                            "the allowed file {pattern:?} holds {part:?}, and a part is a name, a lone \
                             `*`, or a last `**`"
                        ));
                    }
                }
                if matches!(parts[0], "*" | "**") {
                    return Err(format!(
                        "the allowed file {pattern:?} begins with {:?}, so it names any file of the \
                         configuration directory",
                        parts[0]
                    ));
                }
                let protected = NEVER_ALLOWED_BELOW_CONFIG
                    .iter()
                    .map(|path| (*path, "no entry may allow"))
                    .chain(absent.iter().map(|path| (*path, "the entry lists as absent")));
                for (path, why) in protected {
                    let held: Vec<&str> = path.split('/').collect();
                    if pattern_reaches(&parts, &held) {
                        return Err(format!(
                            "the allowed file {pattern:?} would name {path:?}, which {why}"
                        ));
                    }
                }
                Ok(below.to_owned())
            })
            .collect()
    }

    /// The words the entry types after the command and gives on its command line (its arguments,
    /// then its switches, `{run}` and `{work}` filled in) as keys of the agent's configuration file,
    /// each a dotted key and the text of its value: `-c key=value` is that key and value, `--disable
    /// name` and `--enable name` the key `features.name` set to false and to true, and `-a` and `-s`
    /// the keys `approval_policy` and `sandbox_mode`. A key the words give twice with one value is
    /// kept once.
    ///
    /// A launch that types an option is not one a command integration serves, so a driver that
    /// starts the agent through one types the command alone and gives the agent these keys in its
    /// file instead.
    ///
    /// # Errors
    ///
    /// Returns the word that no key stands for, or the key the words give two values.
    pub fn switches_as_keys(
        &self,
        root: &str,
        work: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let words: Vec<String> = self
            .arguments
            .iter()
            .cloned()
            .chain(
                self.switches
                    .iter()
                    .map(|switch| switch.replace("{run}", root).replace("{work}", work)),
            )
            .collect();
        let mut keys: Vec<(String, String)> = Vec::new();
        let mut put = |key: String, value: String| -> Result<(), String> {
            match keys.iter().find(|(existing, _)| *existing == key) {
                Some((_, earlier)) if *earlier == value => Ok(()),
                Some(_) => Err(format!("the words give {key} two values")),
                None => {
                    keys.push((key, value));
                    Ok(())
                }
            }
        };
        let mut words = words.iter();
        while let Some(word) = words.next() {
            let mut value = || {
                words
                    .next()
                    .ok_or_else(|| format!("{word:?} is the last word, and it takes a value"))
            };
            match word.as_str() {
                "-c" | "--config" => {
                    let setting = value()?;
                    let (key, text) = setting
                        .split_once('=')
                        .ok_or_else(|| format!("{setting:?} is not key=value"))?;
                    put(key.trim().to_owned(), text.trim().to_owned())?;
                }
                "--disable" | "--enable" => {
                    let feature = value()?;
                    put(
                        format!("features.{feature}"),
                        (word.as_str() == "--enable").to_string(),
                    )?;
                }
                "-a" | "--ask-for-approval" => {
                    put("approval_policy".to_owned(), format!("{:?}", value()?))?;
                }
                "-s" | "--sandbox" => {
                    put("sandbox_mode".to_owned(), format!("{:?}", value()?))?;
                }
                other => {
                    return Err(format!(
                        "{other:?} is typed for the agent, and no key of its configuration file \
                         stands for it"
                    ));
                }
            }
        }
        Ok(keys)
    }

    /// The text of the newer build's configuration file: the entry's switches as keys, then the keys
    /// the newer build writes when its terminal program first starts ([`NEWER_BUILD_WRITES`]) with
    /// the values it writes, so that the start changes no byte of the file; and none of the text of
    /// the entry's own configuration directory, which names the provider the pinned build is routed
    /// to, so a build given this file has no provider.
    ///
    /// # Errors
    ///
    /// Returns why the switches are not keys of a file, that the switches give a key the harness
    /// places for the newer build, or that the text is not TOML.
    pub fn newer_configuration(&self, root: &str, work: &str) -> Result<String, String> {
        let keys = self.switches_as_keys(root, work)?;
        let mut text = String::new();
        for (key, value) in &keys {
            text.push_str(&format!("{key} = {value}\n"));
        }
        for (key, value) in NEWER_BUILD_WRITES {
            if keys.iter().any(|(given, _)| given == key) {
                return Err(format!(
                    "the switches give {key}, which the harness places for the newer build"
                ));
            }
            text.push_str(&format!("{key} = {value}\n"));
        }
        text.parse::<toml_edit::DocumentMut>()
            .map_err(|error| format!("the switches as a file are not TOML: {error}"))?;
        Ok(text)
    }

    /// The files of the agent's configuration directory with the keys of [`Account::switches_as_keys`]
    /// written at the top of `file`, before any table the file already holds. The result is read as
    /// TOML, so a key the file already has, or a value that is not TOML, is named.
    ///
    /// # Errors
    ///
    /// Returns why the entry has no such file, a word has no key, or the result is not TOML.
    pub fn configuration_with_switches(
        &self,
        file: &str,
        root: &str,
        work: &str,
    ) -> Result<BTreeMap<String, String>, String> {
        self.configuration_files(file, root, work, true)
    }

    /// [`Account::configuration_with_switches`] for a run that has no login: `file` holds the
    /// switches as keys and none of the entry's own text, which names the provider the pinned build
    /// is routed to, so a build given these files has no provider and no request of a model can
    /// leave it. The entry's other files stay as they are.
    ///
    /// # Errors
    ///
    /// Returns why the entry has no such file, a word has no key, or the result is not TOML.
    pub fn configuration_without_provider(
        &self,
        file: &str,
        root: &str,
        work: &str,
    ) -> Result<BTreeMap<String, String>, String> {
        self.configuration_files(file, root, work, false)
    }

    fn configuration_files(
        &self,
        file: &str,
        root: &str,
        work: &str,
        keep_the_entrys_text: bool,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut files = self
            .config_directory
            .as_ref()
            .map(|directory| directory.files.clone())
            .ok_or_else(|| {
                "the entry gives the agent no configuration directory of the run's own".to_owned()
            })?;
        let own = files
            .get(file)
            .ok_or_else(|| format!("the entry's configuration directory has no {file}"))?;
        let mut text = String::new();
        for (key, value) in self.switches_as_keys(root, work)? {
            text.push_str(&format!("{key} = {value}\n"));
        }
        if keep_the_entrys_text {
            text.push('\n');
            text.push_str(own);
        }
        text.parse::<toml_edit::DocumentMut>()
            .map_err(|error| format!("{file} with the entry's switches is not TOML: {error}"))?;
        files.insert(file.to_owned(), text);
        Ok(files)
    }
}

impl Build {
    /// The pinned file, absolute.
    #[must_use]
    pub fn pinned_file(&self) -> PathBuf {
        self.prefix.join(&self.pinned)
    }

    /// The line typed at the prompt to start the agent, with `port` in place of `{port}`.
    #[must_use]
    pub fn command_line(&self, port: u16) -> String {
        let mut words = vec![self.command.clone()];
        words.extend(
            self.arguments
                .iter()
                .map(|argument| quote(&argument.replace("{port}", &port.to_string()))),
        );
        words.join(" ")
    }

    /// The variables the build list sets in the agent's session itself, which are not the person's
    /// and which its `cleared` names do not take out: the build's own, the account's, the
    /// configuration directory's, the confinement's, and the one the login is.
    #[must_use]
    pub fn names_it_sets(&self) -> Vec<String> {
        let account = self.account.iter();
        self.environment
            .keys()
            .chain(account.clone().flat_map(|account| account.variables.keys()))
            .chain(
                account
                    .clone()
                    .filter_map(|account| account.config_directory.as_ref())
                    .map(|directory| &directory.variable),
            )
            .chain(
                account
                    .clone()
                    .filter_map(|account| account.confinement.as_ref())
                    .flat_map(|confinement| {
                        std::iter::once(&confinement.variable).chain(&confinement.proxy_variables)
                    }),
            )
            .chain(account.filter_map(|account| account.variable.as_ref()))
            .cloned()
            .collect()
    }

    /// Whether every variable the entry sets in the agent's session ([`Build::names_it_sets`]) is one
    /// the session's shell can have: the host's worker drops from a creator's environment the names it
    /// owns (its own prefix, the terminal's identity, the desktop's), so a variable of that kind would
    /// never reach the agent, in silence.
    ///
    /// # Errors
    ///
    /// Returns the first such name, and never a value.
    pub fn names_reach_the_session(&self) -> Result<(), String> {
        match self
            .names_it_sets()
            .into_iter()
            .find(|name| host_owns_variable(&platform_variable_name(name)))
        {
            Some(name) => Err(format!(
                "the entry sets {name}, a variable the host owns and drops from every session, so the agent \
                 would never have it"
            )),
            None => Ok(()),
        }
    }

    /// Whether every switch the account names for the agent's updates and installs is in what every
    /// launch gives the agent, probes included: the build's variables, the account's, its `switches`
    /// (not its `arguments`, which only the parts get), and the files of its configuration
    /// directory. Where the account has `integrated`, the same holds of the switches it gives
    /// while a native bridge is in place, which stand in place of the account's. A build with no
    /// account has no part that gives the agent the network, and is not asked.
    ///
    /// # Errors
    ///
    /// Returns the switch that is not given, or that the account names none.
    pub fn installs_are_off(&self) -> Result<(), String> {
        let Some(account) = &self.account else {
            return Ok(());
        };
        let mut variables = self.environment.clone();
        variables.extend(account.variables.clone());
        // The arguments of every launch, the probes' as much as the parts', since a probe that
        // starts the agent could start its updater too.
        let arguments = account.switches.clone();
        let files = account
            .config_directory
            .as_ref()
            .map(|directory| directory.files.clone())
            .unwrap_or_default();
        installs_off(&account.installs_off, &variables, &arguments, &files)?;
        if let Some(integrated) = &account.integrated {
            installs_off(
                &account.installs_off,
                &variables,
                &integrated.switches,
                &files,
            )
            .map_err(|why| format!("with a native bridge in place, {why}"))?;
        }
        Ok(())
    }

    /// What a real leg runs the agent with while its package's native bridge is in place, where
    /// `installs_a_bridge` says that the package the leg installs asks for the capability that
    /// installs one: none where it asks for none.
    ///
    /// # Errors
    ///
    /// Returns what the entry lacks where the package installs a bridge: the account, its
    /// `integrated`, the probes first, arguments and switches without `--strict-mcp-config`, or a
    /// probe.
    pub fn integrated_for(&self, installs_a_bridge: bool) -> Result<Option<&Integrated>, String> {
        if !installs_a_bridge {
            return Ok(None);
        }
        let package = &self.package;
        let Some(integrated) = self
            .account
            .as_ref()
            .and_then(|account| account.integrated.as_ref())
        else {
            return Err(format!(
                "{package} installs a native bridge, and the entry says nothing of how the agent runs \
                 with it in place (`account.integrated`)"
            ));
        };
        if integrated.order()[0] != Step::Probes {
            return Err(format!(
                "{package} installs a native bridge, and the entry's probes do not run before the \
                 host applies its recipe"
            ));
        }
        for (which, words) in [
            ("arguments", &integrated.arguments),
            ("switches", &integrated.switches),
        ] {
            if words.iter().any(|word| is_strict_mcp_config(word)) {
                return Err(format!(
                    "{package} installs a native bridge, and the entry's {which} with it in place give \
                     {STRICT_MCP_CONFIG}, which by the vendor's reference makes the agent ignore the bridge's server"
                ));
            }
        }
        if integrated.isolated.is_empty() {
            return Err(format!(
                "{package} installs a native bridge, and the entry has no probe of what the agent \
                 loads with it in place"
            ));
        }
        Ok(Some(integrated))
    }

    /// Takes out of `variables`, the environment a part's session is to be created with, every
    /// variable the account's `cleared` names but for the ones the build list sets itself, and
    /// returns the names it took out, never a value. A build with no account clears nothing here.
    pub fn without_provider_keys(&self, variables: &mut Vec<(String, String)>) -> Vec<String> {
        let Some(account) = &self.account else {
            return Vec::new();
        };
        crate::keys::strip(variables, &account.cleared, &self.names_it_sets())
    }
}

/// What a part reads before it starts anything.
#[derive(Clone, Debug)]
pub struct Inputs {
    /// The build under test.
    pub build: Build,
    /// The signed catalogue generation the package is installed from.
    pub generation: PathBuf,
    /// The file the part appends its outcome to.
    pub result: PathBuf,
}

impl Inputs {
    /// The inputs this run was given, or nothing when it was given none.
    ///
    /// # Panics
    ///
    /// Panics when [`REQUIRE_VARIABLE`] promised the inputs and one is missing, and when the build
    /// file is not one: a part that skipped instead would report nothing for a build it was asked
    /// to run.
    #[must_use]
    pub fn from_environment(part: &str) -> Option<Self> {
        let named = |variable: &str| {
            std::env::var_os(variable)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let (Some(build), Some(generation), Some(result)) = (
            named(BUILD_VARIABLE),
            named(GENERATION_VARIABLE),
            named(RESULT_VARIABLE),
        ) else {
            let required = std::env::var(REQUIRE_VARIABLE).is_ok_and(|value| value == "1");
            assert!(
                !required,
                "{REQUIRE_VARIABLE}=1 and {BUILD_VARIABLE}, {GENERATION_VARIABLE} or \
                 {RESULT_VARIABLE} names nothing, so part {part} could not run"
            );
            eprintln!(
                "skipping: part {part}: {BUILD_VARIABLE}, {GENERATION_VARIABLE} and \
                 {RESULT_VARIABLE} name no build to run"
            );
            return None;
        };
        let build = read_build(&build);
        if let Some(confinement) = build
            .account
            .as_ref()
            .and_then(|account| account.confinement.as_ref())
            && let Err(why) = confinement.check_paths()
        {
            panic!("the build file's confinement: {why}");
        }
        Some(Self {
            build,
            generation,
            result,
        })
    }
}

/// Reads the build list's entry a file holds.
///
/// # Panics
///
/// Panics when the file cannot be read or is not an entry, when the entry sets a variable the host
/// owns ([`Build::names_reach_the_session`]), and when its account's absent paths or allowed files
/// are not ones the harness reads ([`Account::allowed_below_config`]), among them: a name that is
/// not printable ASCII; an absent path that begins with neither `/` nor one of the five directory
/// placeholders, that holds a placeholder after its first part (the live form
/// `/Library/Managed Preferences/{user}/` is kept: it is `{user}` as a whole part of an absolute
/// path), that holds an empty part, `.` or `..`, or that is `{config}` alone; and an allowed file
/// that names a settings file, the `rules` directory or an absent path spelled `{config}/`. The read
/// cannot say whether a path that begins with another placeholder lies below the configuration
/// directory, since that depends on the directory a leg uses: `absent_paths_under` decides it where
/// the leg expands the list.
#[must_use]
pub fn read_build(path: &Path) -> Build {
    let bytes = std::fs::read(path)
        .unwrap_or_else(|error| panic!("the build file {}: {error}", path.display()));
    let build: Build = serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("the build file {}: {error}", path.display()));
    build
        .names_reach_the_session()
        .unwrap_or_else(|why| panic!("the build file {}: {why}", path.display()));
    if let Some(account) = &build.account {
        account
            .allowed_below_config()
            .unwrap_or_else(|why| panic!("the build file {}: {why}", path.display()));
    }
    build
}

/// Quotes one word for a POSIX shell line.
#[must_use]
pub fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:=@+,".contains(&byte))
    {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    fn probe(shows: &[&str], lines: &[&str], lacks: &[&str]) -> Probe {
        Probe {
            arguments: Vec::new(),
            shows: owned(shows),
            lines: owned(lines),
            lacks: owned(lacks),
            accepted: None,
            shows_within: None,
        }
    }

    #[test]
    fn a_path_the_build_list_names_lies_inside_the_data_directory_and_holds_no_credential() {
        let confinement = |reported: &[&str], logs: &[&str], state: &str| -> Confinement {
            serde_json::from_value(serde_json::json!({
                "profile": "/p.sb", "data": ".agent", "variable": "HOME_VARIABLE",
                "hosts": ["api.example"], "proxy_variables": ["HTTPS_PROXY"],
                "provider": "providers.x",
                "servers": {"source": "mcp.json", "member": "servers", "file": ".agent/mcp.json", "entry": {}},
                "process_names": ["agent"], "unasked_tools": [], "reported": reported,
                "title_requests": {
                    "log_mark": "title", "logs": logs, "state_file": state,
                    "state_key": "kind", "state_value": "generated",
                },
                "residuals": ["a limit"],
            }))
            .expect("a confinement")
        };
        assert_eq!(
            confinement(
                &["cache", "logs/agent.log", "sessions/.index-dirty"],
                &["logs/agent.log", "logs/agent.log.1"],
                "state.json"
            )
            .check_paths(),
            Ok(())
        );
        for bad in [
            "/etc",
            "../outside",
            "cache/../../x",
            "",
            "cache//x",
            "credentials",
            "credentials/slot.json",
            "oauth/key",
        ] {
            assert!(
                confinement(&[bad], &[], "state.json")
                    .check_paths()
                    .is_err(),
                "{bad:?} is not a path the build list may name"
            );
            assert!(
                confinement(&[], &[bad], "state.json")
                    .check_paths()
                    .is_err(),
                "{bad:?} is not a log the build list may name"
            );
            assert!(
                confinement(&[], &[], bad).check_paths().is_err(),
                "{bad:?} is not a state file the build list may name"
            );
        }
    }

    #[test]
    fn a_probe_needs_each_text_and_whole_line_and_none_of_what_it_must_lack() {
        let servers = owned(&["notifier", "lookup"]);
        let answer =
            "hooks        stable   false\nplugins   stable  false\nLogged in using ChatGPT\n";
        assert_eq!(
            probe(
                &["Logged in using ChatGPT"],
                &["hooks stable false"],
                &["{servers}"]
            )
            .check(answer, &servers, None),
            Ok(())
        );
        assert_eq!(
            probe(&[], &["hooks stable false"], &[]).check("my_hooks stable false\n", &[], None),
            Err("it has no line \"hooks stable false\"".to_owned()),
            "a line is whole, not a line's end"
        );
        assert_eq!(
            probe(&["loggedIn\":true"], &[], &[]).check("{\"loggedIn\": true}", &[], None),
            Ok(()),
            "a text is found with spaces aside"
        );
        assert_eq!(
            probe(&[], &[], &["{servers}"]).check("uses LOOKUP here", &servers, None),
            Err("it holds \"lookup\"".to_owned()),
            "what it must lack is compared without regard to case"
        );
    }

    /// A probe of a JSON answer that accepts the block carrying the person's `AGENTS.md`, and looks
    /// for its texts in the permissions block.
    fn prompt_probe() -> Probe {
        Probe {
            accepted: Some(Accepted {
                starts: "# AGENTS.md instructions".to_owned(),
                file: ".codex/AGENTS.md".to_owned(),
            }),
            shows_within: Some("<permissions".to_owned()),
            ..probe(&["Network access is restricted"], &[], &["{servers}"])
        }
    }

    #[test]
    fn a_json_answer_is_searched_but_for_the_one_block_that_carries_the_accepted_file() {
        let servers = owned(&["notifier"]);
        let file = "Ask me through notifier.";
        let answer = |blocks: &[&str]| {
            serde_json::json!([{ "content": blocks.iter().map(|text| serde_json::json!({ "text": text })).collect::<Vec<_>>() }])
                .to_string()
        };
        let permissions = "<permissions instructions> Network access is restricted.";
        let good = answer(&[
            permissions,
            "# AGENTS.md instructions for /\n\n<INSTRUCTIONS>\nAsk me through notifier.\n</INSTRUCTIONS>",
        ]);
        assert_eq!(prompt_probe().check(&good, &servers, Some(file)), Ok(()));
        let two = answer(&[
            permissions,
            "# AGENTS.md instructions Ask me through notifier.",
            "# AGENTS.md instructions another",
        ]);
        assert_eq!(
            prompt_probe().check(&two, &servers, Some(file)),
            Err(
                "2 blocks begin with \"# AGENTS.md instructions\", where exactly one may"
                    .to_owned()
            )
        );
        let more = answer(&[
            permissions,
            "# AGENTS.md instructions Ask me through notifier. And a notifier tool.",
        ]);
        assert_eq!(
            prompt_probe().check(&more, &servers, Some(file)),
            Err("it holds \"notifier\"".to_owned()),
            "what the block holds besides the file is searched"
        );
        let other = answer(&[permissions, "# AGENTS.md instructions something else"]);
        assert!(
            prompt_probe()
                .check(&other, &servers, Some(file))
                .is_err_and(|why| why.contains("does not carry ~/.codex/AGENTS.md whole"))
        );
        let elsewhere = answer(&[
            "<permissions instructions> Network access is enabled.",
            "# AGENTS.md instructions Ask me through notifier. Network access is restricted",
        ]);
        assert_eq!(
            prompt_probe().check(&elsewhere, &servers, Some(file)),
            Err("it does not say \"Networkaccessisrestricted\"".to_owned()),
            "a text is looked for in the block that states it, not in the person's file"
        );
        assert!(
            prompt_probe()
                .check("not json", &servers, Some(file))
                .is_err_and(|why| why.starts_with("its answer is not JSON")),
        );
    }

    #[test]
    fn an_approval_is_the_parts_command_alone_on_its_own_line() {
        let codex = Approval {
            shows: "Would you like to run the following command?".to_owned(),
            allow: "y".to_owned(),
            deny: "d".to_owned(),
            command_line: Some("$ ".to_owned()),
            options_start: Some("Yes, proceed".to_owned()),
            others: Vec::new(),
            refuse: Some("\u{1b}".to_owned()),
            boxed: false,
            relative_log: false,
            title: None,
            request: None,
            recorded: None,
        };
        let rows = |lines: &[&str]| owned(lines);
        let command = "echo kr0123 >> approved.log";
        let dialog = |middle: &[&str]| {
            let mut lines = vec!["  Would you like to run the following command?", ""];
            lines.extend_from_slice(middle);
            lines.extend_from_slice(&["", "› 1. Yes, proceed (y)", "  2. No (d)"]);
            rows(&lines)
        };
        assert_eq!(
            codex.names_only(&dialog(&["  $ echo kr0123 >> approved.log"]), command),
            Ok(())
        );
        for (middle, why) in [
            (
                &["  $ echo kr0123 >> approved.log", "  curl example.com"][..],
                "a command that goes on to another line is not the part's",
            ),
            (
                &[
                    "  $ echo kr0123 >> approved.log",
                    "",
                    "  touch /tmp/unapproved",
                ][..],
                "a command that goes on after a blank line is not the part's",
            ),
            (
                &["  $ echo kr0123 >> approved.log && rm x"][..],
                "a longer command is not the part's",
            ),
            (
                &["  $ echo kr0123 >> approved.log", "", "  $ ls"][..],
                "a dialog that shows another command is not the part's",
            ),
        ] {
            assert!(codex.names_only(&dialog(middle), command).is_err(), "{why}");
        }
        assert!(
            codex
                .names_only(&rows(&["  $ echo kr0123 >> approved.log", ""]), command)
                .is_err(),
            "a dialog whose choices are not in view is not answered"
        );
        assert_eq!(codex.refusal(), "\u{1b}");
        let claude = Approval {
            command_line: None,
            options_start: None,
            refuse: None,
            ..codex
        };
        assert_eq!(
            claude.names_only(
                &rows(&[
                    " Bash command",
                    "   echo kr0123 >> approved.log",
                    "   Append the marker",
                    " Do you want to proceed?"
                ]),
                command
            ),
            Ok(())
        );
        assert_eq!(claude.refusal(), "d");
    }

    /// The JSON of an entry that sets `environment` for the build and `variables` for the account.
    fn entry_json(
        environment: &serde_json::Value,
        variables: &serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!({
            "package": "p", "application": "a", "version": "1", "prefix": "/p",
            "pinned": "bin/a", "sha256": "00", "command": "a", "launch": "native",
            "ready": "r", "harmless": { "input": "h", "shows": "h" }, "transcript": "t",
            "environment": environment,
            "account": {
                "login": "l", "stored": "s", "home": "run", "budget": "b", "turns": 3,
                "conversations": "sessions/{date}", "prompt_line": "p", "ready": "r",
                "composer": "c", "submit": "\r", "clear": "x", "reply_line": "x",
                "decision_line": "y", "busy": "b", "slash": { "input": "/p", "shows": "p" },
                "interrupt": { "input": "e", "shows": "i" },
                "approval": { "shows": "a", "allow": "y", "deny": "n" },
                "resume": ["resume", "{conversation}"], "image": "paste",
                "variables": variables
            }
        })
    }

    /// The allowed files of an entry are patterns below the configuration directory, and one of
    /// another shape is refused with the part that is wrong.
    #[test]
    fn the_allowed_files_of_an_entry_are_patterns_below_the_configuration_directory() {
        let allowed = |list: serde_json::Value| -> Result<Vec<String>, String> {
            let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
            entry["account"]["allowed"] = list;
            serde_json::from_value::<Build>(entry)
                .expect("an entry")
                .account
                .expect("an account")
                .allowed_below_config()
        };
        assert_eq!(
            allowed(serde_json::json!([])),
            Ok(Vec::new()),
            "an entry that names none allows none"
        );
        assert_eq!(
            allowed(serde_json::json!([
                "{config}/.claude.json",
                "{config}/projects/**",
                "{config}/plugins/*/x"
            ])),
            Ok(vec![
                ".claude.json".to_owned(),
                "projects/**".to_owned(),
                "plugins/*/x".to_owned()
            ])
        );
        // A refused pattern is asserted by the words of the rule that refused it. Every refusal
        // quotes the pattern, so a check for a part of the pattern in the reason holds for any
        // rule, and a pattern that two rules refuse would pass with either rule gone. A pattern
        // that begins with `*` or `**` is also refused by the reach rule (it names `rules`, which no
        // entry may allow), so the leading rule changes only the words of that refusal.
        let not_below =
            |bad: &str| format!("the allowed file {bad:?} does not begin with `{{config}}/`");
        let part_rule = |bad: &str, part: &str| {
            format!(
                "the allowed file {bad:?} holds {part:?}, and a part is a name, a lone \
                 `*`, or a last `**`"
            )
        };
        let leading_rule = |bad: &str, part: &str| {
            format!(
                "the allowed file {bad:?} begins with {part:?}, so it names any file of the \
                 configuration directory"
            )
        };
        for (bad, why) in [
            ("/home/.claude.json", not_below("/home/.claude.json")),
            ("{config}/../x", part_rule("{config}/../x", "..")),
            ("{config}/a*b", part_rule("{config}/a*b", "a*b")),
            // `**` before a part, in a pattern that does not begin with it: no other rule refuses it.
            ("{config}/x/**/y", part_rule("{config}/x/**/y", "**")),
            // The part rule is applied before the leading rule.
            ("{config}/**/x", part_rule("{config}/**/x", "**")),
            (
                "{config}/{home}/x",
                part_rule("{config}/{home}/x", "{home}"),
            ),
            ("{config}/a//b", part_rule("{config}/a//b", "")),
            ("{config}/", part_rule("{config}/", "")),
            // A pattern that begins with `*` or `**` and holds no part the part rule refuses.
            ("{config}/**", leading_rule("{config}/**", "**")),
            ("{config}/*", leading_rule("{config}/*", "*")),
            ("{config}/*/x", leading_rule("{config}/*/x", "*")),
        ] {
            assert_eq!(allowed(serde_json::json!([bad])), Err(why), "{bad}");
        }
    }

    /// The allowed files of an entry whose absent list is `absent`, as the harness reads them.
    fn allowed_files(absent: &[&str], list: &[&str]) -> Result<Vec<String>, String> {
        let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        entry["account"]["absent"] = serde_json::json!(absent);
        entry["account"]["allowed"] = serde_json::json!(list);
        serde_json::from_value::<Build>(entry)
            .expect("an entry")
            .account
            .expect("an account")
            .allowed_below_config()
    }

    /// An absent path below the configuration directory whose rest holds an empty part, `.` or
    /// `..` is refused where the entry is read, with or without an allowed file: written so, it
    /// names the file of the plain path and escapes a comparison of names as they are written.
    #[test]
    fn an_absent_path_below_the_configuration_directory_that_is_not_plain_is_refused() {
        for bad in [
            "{config}/./.claude.json",
            "{config}/a//b",
            "{config}/../x",
            "{config}/x/",
            "{config}/",
        ] {
            for list in [&[][..], &["{config}/.claude.json"][..]] {
                let why = allowed_files(&[bad], list).expect_err(bad);
                assert!(
                    why.contains(&format!("the absent path {bad:?}")),
                    "{bad} with {list:?}: {why}"
                );
            }
        }
        assert_eq!(
            allowed_files(&["{config}/.claude.json", "{work}/x"], &["{config}/p/**"]),
            Ok(vec!["p/**".to_owned()]),
            "a plain absent path, and one outside the configuration directory, are not refused"
        );
    }

    /// An absent path of any form whose parts hold an empty part, `.` or `..` is refused where the
    /// entry is read: the expansion of a placeholder before it can lead into the configuration
    /// directory, and `..` takes off the part before it, so such a path can name a file that its
    /// plain parts do not show (`/etc/../x` names `/x`).
    #[test]
    fn an_absent_path_with_an_empty_part_a_dot_or_a_dot_dot_is_refused_wherever_it_lies() {
        for bad in [
            "{work}/./x",
            "{home}/a//b",
            "{ancestors}/../x",
            "{person}/x/",
            "{work}/",
            "/etc/../x",
            "//etc/x",
            "/etc/x/",
            "/",
        ] {
            for list in [&[][..], &["{config}/.claude.json"][..]] {
                let why = allowed_files(&[bad], list).expect_err(bad);
                assert!(
                    why.contains(&format!("the absent path {bad:?} holds")),
                    "{bad} with {list:?}: {why}"
                );
            }
        }
    }

    /// An absent path begins with `/` or with one of the five directory placeholders: a relative
    /// path is looked at from the test's own directory, which is not where the agent reads.
    #[test]
    fn an_absent_path_that_begins_with_neither_a_slash_nor_a_directory_placeholder_is_refused() {
        for bad in [".mcp.json", "~/.claude.json", "x/{user}/y", "etc/x"] {
            for list in [&[][..], &["{config}/.claude.json"][..]] {
                let why = allowed_files(&[bad], list).expect_err(bad);
                assert!(
                    why.contains(&format!(
                        "the absent path {bad:?} begins with neither `/` nor a directory placeholder"
                    )),
                    "{bad} with {list:?}: {why}"
                );
            }
        }
    }

    /// `{config}` alone is the configuration directory, which the run always makes, so an entry that
    /// lists it as absent could not run.
    #[test]
    fn the_configuration_directory_itself_is_not_an_absent_path() {
        for list in [&[][..], &["{config}/.claude.json"][..]] {
            let why = allowed_files(&["{config}"], list).expect_err("{config} alone");
            assert!(
                why.contains("the absent path \"{config}\" is the configuration directory itself"),
                "{list:?}: {why}"
            );
        }
    }

    /// The lists the claude-code entry is to carry (the live absent list without
    /// `{config}/settings.json`, and the files a signed-in run writes beside the recipe) are read.
    #[test]
    fn the_lists_the_claude_code_entry_is_to_carry_are_read() {
        let absent = [
            "{config}/settings.local.json",
            "{work}/.claude/settings.json",
            "{work}/.claude/settings.local.json",
            "{work}/.mcp.json",
            "/Library/Application Support/ClaudeCode/managed-settings.json",
            "/Library/Application Support/ClaudeCode/managed-mcp.json",
            "/Library/Application Support/ClaudeCode/managed-settings.d",
            "/Library/Managed Preferences/com.anthropic.claudecode.plist",
            "/Library/Managed Preferences/{user}/com.anthropic.claudecode.plist",
        ];
        let allowed = [
            "{config}/.claude.json",
            "{config}/projects/**",
            "{config}/plugins/installed_plugins.json",
            "{config}/plugins/data/kalareach-channels-skills-dir/**",
        ];
        assert_eq!(
            allowed_files(&absent, &allowed),
            Ok(vec![
                ".claude.json".to_owned(),
                "projects/**".to_owned(),
                "plugins/installed_plugins.json".to_owned(),
                "plugins/data/kalareach-channels-skills-dir/**".to_owned(),
            ])
        );
    }

    /// A name of an absent path or an allowed file is printable ASCII (0x20 to 0x7E): a composed
    /// letter and its decomposed form are two names to [`same_name`] and one on a volume that
    /// ignores the difference, and a control byte is no name an entry may write.
    #[test]
    fn a_name_that_is_not_printable_ascii_is_refused_where_the_entry_is_read() {
        let composed = "{config}/caf\u{e9}";
        let decomposed = "{config}/cafe\u{301}";
        let why =
            allowed_files(&[composed], &[decomposed]).expect_err("an absent path with an accent");
        assert!(
            why.contains(&format!(
                "the absent path {composed:?} is not printable ASCII"
            )),
            "{why}"
        );
        let why = allowed_files(&["{config}/cafe"], &[decomposed])
            .expect_err("an allowed file with an accent");
        assert!(
            why.contains(&format!(
                "the allowed file {decomposed:?} is not printable ASCII"
            )),
            "{why}"
        );
        for bad in [
            "{work}/a\u{7}b",
            "{work}/a\tb",
            "{home}/x\n",
            "/etc/\u{7f}",
            "{work}/\u{e9}",
        ] {
            let why = allowed_files(&[bad], &[]).expect_err(bad);
            assert!(
                why.contains(&format!("the absent path {bad:?} is not printable ASCII")),
                "{bad}: {why}"
            );
        }
        for bad in [
            "{config}/a\u{0}b",
            "{config}/a\u{1b}[0m",
            "{config}/\u{4e2d}",
        ] {
            let why = allowed_files(&[], &[bad]).expect_err(bad);
            assert!(
                why.contains(&format!("the allowed file {bad:?} is not printable ASCII")),
                "{bad}: {why}"
            );
        }
        assert_eq!(
            allowed_files(&["{work}/a b~", "/etc/ x/~"], &["{config}/ p ~/**"]),
            Ok(vec![" p ~/**".to_owned()]),
            "a space and a tilde are printable ASCII"
        );
    }

    /// A placeholder is an absent path's whole first part, from the five that stand for a
    /// directory, or `{user}` as a whole part of a path that begins with none: any other spelling is
    /// refused where the entry is read, since expanded it can name a file below the configuration
    /// directory that the comparison with the allowed files does not see.
    #[test]
    fn an_absent_path_with_a_placeholder_where_it_may_not_be_is_refused() {
        for bad in [
            "/{config}/.claude.json",
            "{config}/{user}.json",
            "x/{config}/y",
            "{config}x/y",
            "{home}/a/{work}",
            "/etc/{home}/x",
            "/etc/{user}x/y",
            "{user}/x",
            "{nothing}/x",
            "{config",
            "a}b",
        ] {
            for list in [&[][..], &["{config}/.claude.json"][..]] {
                let why = allowed_files(&[bad], list).expect_err(bad);
                assert!(
                    why.contains(&format!("the absent path {bad:?} holds a placeholder")),
                    "{bad} with {list:?}: {why}"
                );
            }
        }
        // The spellings the live entries use pass: a leading placeholder, and the account's name
        // as a whole part of an absolute path.
        let live = [
            "{config}/settings.json",
            "{work}/.mcp.json",
            "{home}/.config/opencode/auth.json",
            "{person}/.kimi-code/plugins",
            "{ancestors}/.gemini/.env",
            "/Library/Managed Preferences/{user}/com.anthropic.claudecode.plist",
            "/etc/claude/managed-settings.json",
        ];
        assert_eq!(
            allowed_files(&live, &["{config}/p/**"]),
            Ok(vec!["p/**".to_owned()])
        );
    }

    /// Names that differ from a protected name only in letter case are that name, so an allowed
    /// file that names one is refused: the volume a run lives on may ignore letter case.
    #[test]
    fn an_allowed_file_that_names_a_protected_path_in_another_letter_case_is_refused() {
        let absent = ["{config}/.claude.json", "{config}/.gemini/GEMINI.md"];
        for (bad, path) in [
            ("{config}/Settings.JSON", "settings.json"),
            ("{config}/SETTINGS.LOCAL.JSON", "settings.local.json"),
            ("{config}/Rules/**", "rules"),
            ("{config}/.CLAUDE.json", ".claude.json"),
            ("{config}/.Gemini/*", ".gemini/GEMINI.md"),
            ("{config}/.gemini/gemini.MD", ".gemini/GEMINI.md"),
        ] {
            let why = allowed_files(&absent, &[bad]).expect_err(bad);
            assert!(
                why.contains(&format!("{bad:?}")) && why.contains(&format!("{path:?}")),
                "{bad}: {why}"
            );
        }
    }

    /// An allowed file that could name a file that must stay absent, or a file of the agent's
    /// settings, is refused where the entry is read, with the pattern and the path it would name.
    #[test]
    fn an_allowed_file_that_could_name_a_file_that_must_stay_absent_or_a_settings_file_is_refused()
    {
        let allowed = allowed_files;
        // A pattern that begins with a wildcard names any file of the directory.
        for bad in ["{config}/**", "{config}/*", "{config}/*/x"] {
            let why = allowed(&[], &[bad]).expect_err(bad);
            assert!(
                why.contains(&format!("{bad:?}")) && why.contains("any file"),
                "{bad}: {why}"
            );
        }
        // The settings files and the rules directory, whatever the entry's absent list says.
        for (bad, path) in [
            ("{config}/settings.json", "settings.json"),
            ("{config}/settings.local.json", "settings.local.json"),
            ("{config}/rules/**", "rules"),
            ("{config}/rules/a/b", "rules"),
        ] {
            let why = allowed(&[], &[bad]).expect_err(bad);
            assert!(
                why.contains(&format!("{bad:?}"))
                    && why.contains(&format!("{path:?}"))
                    && why.contains("no entry may allow"),
                "{bad}: {why}"
            );
        }
        // A path the entry lists as absent below the configuration directory, named exactly, as a
        // directory's contents, or by a lone `*` in one of its parts.
        let absent = [
            "{config}/.claude.json",
            "{config}/.gemini/GEMINI.md",
            "{work}/.mcp.json",
        ];
        for (bad, path) in [
            ("{config}/.claude.json", ".claude.json"),
            ("{config}/.gemini/GEMINI.md", ".gemini/GEMINI.md"),
            ("{config}/.gemini/**", ".gemini/GEMINI.md"),
            ("{config}/.gemini/*", ".gemini/GEMINI.md"),
            ("{config}/.claude.json/x", ".claude.json"),
        ] {
            let why = allowed(&absent, &[bad]).expect_err(bad);
            assert!(
                why.contains(&format!("{bad:?}"))
                    && why.contains(&format!("{path:?}"))
                    && why.contains("lists as absent"),
                "{bad}: {why}"
            );
        }
        // The files the agent's own use writes pass, and so does a name that only begins like an
        // absent path or a path of the working directory.
        assert_eq!(
            allowed(
                &absent,
                &[
                    "{config}/projects/**",
                    "{config}/plugins/installed_plugins.json",
                    "{config}/.gemini/other",
                    "{config}/.claude.jsonl",
                    "{config}/.mcp.json",
                ]
            ),
            Ok(vec![
                "projects/**".to_owned(),
                "plugins/installed_plugins.json".to_owned(),
                ".gemini/other".to_owned(),
                ".claude.jsonl".to_owned(),
                ".mcp.json".to_owned(),
            ])
        );
    }

    /// A build file whose allowed files could name a file that must stay absent is refused where it
    /// is read: no part and no case is started from it.
    #[test]
    fn a_build_file_with_a_broad_allowed_file_is_refused_where_it_is_read() {
        let file = std::env::temp_dir().join(format!("kr-entry-{}.json", kr_ipc::new_uuid()));
        let write = |allowed: serde_json::Value| {
            let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
            entry["account"]["allowed"] = allowed;
            std::fs::write(&file, serde_json::to_vec(&entry).expect("the entry's text"))
                .expect("writes the entry");
        };
        write(serde_json::json!(["{config}/projects/**"]));
        let _ = read_build(&file);
        write(serde_json::json!(["{config}/**"]));
        let refused = std::panic::catch_unwind(|| read_build(&file));
        std::fs::remove_file(&file).expect("removes the entry");
        let panic = refused.expect_err("an entry that allows every file is refused");
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default();
        assert!(said.contains("{config}/**"), "{said}");
    }

    /// An entry whose account carries `integrated`.
    fn with_integrated(integrated: serde_json::Value) -> Build {
        let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        entry["account"]["integrated"] = integrated;
        serde_json::from_value(entry).expect("an entry")
    }

    /// An `integrated` member that a leg may run with.
    fn integrated() -> serde_json::Value {
        serde_json::json!({
            "arguments": ["--model", "haiku"],
            "switches": ["--setting-sources", "project"],
            "isolated": [{ "arguments": ["mcp", "list"], "shows": ["kalareach"] }],
            "probes_before_the_recipe": true
        })
    }

    /// The member `integrated` of an account parses, and a member it does not know is refused.
    #[test]
    fn the_integrated_member_of_an_account_parses_and_an_unknown_member_of_it_is_refused() {
        let build = with_integrated(integrated());
        let read = build
            .account
            .as_ref()
            .and_then(|account| account.integrated.as_ref())
            .expect("the member");
        assert_eq!(read.arguments, ["--model", "haiku"]);
        assert_eq!(read.switches, ["--setting-sources", "project"]);
        assert_eq!(read.isolated.len(), 1);
        assert_eq!(read.isolated[0].arguments, ["mcp", "list"]);
        assert!(read.probes_before_the_recipe);
        let mut unknown = integrated();
        unknown["strict"] = serde_json::json!(true);
        let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        entry["account"]["integrated"] = unknown;
        let refused = serde_json::from_value::<Build>(entry).expect_err("an unknown member");
        assert!(refused.to_string().contains("strict"), "{refused}");
        // The arguments are the entry's to state: a member without them is not read.
        let mut without = integrated();
        without
            .as_object_mut()
            .expect("a member")
            .remove("arguments");
        let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        entry["account"]["integrated"] = without;
        let refused = serde_json::from_value::<Build>(entry).expect_err("no arguments");
        assert!(refused.to_string().contains("arguments"), "{refused}");
    }

    /// The probes come first where the entry says they run before the recipe, and the recipe first
    /// where it does not.
    #[test]
    fn the_probes_run_before_the_recipe_where_the_entry_says_so() {
        let mut before = integrated();
        let read = |member: &serde_json::Value| -> [Step; 2] {
            with_integrated(member.clone())
                .account
                .and_then(|account| account.integrated)
                .expect("the member")
                .order()
        };
        assert_eq!(read(&before), [Step::Probes, Step::Recipe]);
        before["probes_before_the_recipe"] = serde_json::json!(false);
        assert_eq!(read(&before), [Step::Recipe, Step::Probes]);
    }

    /// A leg whose package installs a native bridge is refused for each thing the entry lacks, and
    /// one whose package installs none is given nothing and needs nothing.
    #[test]
    fn a_leg_whose_package_installs_a_bridge_needs_the_entry_to_say_how_the_agent_runs_with_it() {
        let given = with_integrated(integrated());
        assert!(
            given
                .integrated_for(true)
                .expect("a leg that may run")
                .is_some()
        );
        // No member at all.
        let entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        let bare: Build = serde_json::from_value(entry).expect("an entry");
        let why = bare.integrated_for(true).expect_err("no member");
        assert!(why.contains("account.integrated"), "{why}");
        assert!(matches!(bare.integrated_for(false), Ok(None)));
        // Each member that is not as it must be.
        for (member, said) in [
            (
                serde_json::json!({ "probes_before_the_recipe": false }),
                "do not run before the host applies its recipe",
            ),
            (
                serde_json::json!({ "switches": ["--strict-mcp-config"] }),
                "switches with it in place give --strict-mcp-config",
            ),
            (
                serde_json::json!({ "switches": ["--strict-mcp-config=true"] }),
                "switches with it in place give --strict-mcp-config",
            ),
            (
                serde_json::json!({ "arguments": ["--model", "haiku", "--strict-mcp-config"] }),
                "arguments with it in place give --strict-mcp-config",
            ),
            (
                serde_json::json!({ "arguments": ["--strict-mcp-config=true"] }),
                "arguments with it in place give --strict-mcp-config",
            ),
            (
                serde_json::json!({ "isolated": [] }),
                "no probe of what the agent loads",
            ),
        ] {
            let mut changed = integrated();
            for (key, value) in member.as_object().expect("a member") {
                changed[key] = value.clone();
            }
            let why = with_integrated(changed)
                .integrated_for(true)
                .expect_err("a member that is not as it must be");
            assert!(why.contains(said), "{said}: {why}");
        }
    }

    /// The claude-code entry of the plugins repository (`fixtures/agents/builds.json`) gives
    /// `--strict-mcp-config` in the account's own arguments. The entry check of a leg whose package
    /// installs a bridge returns the arguments of `integrated`, which leave it out, and not the
    /// account's. The check reads the entry only: no leg runs here.
    #[test]
    fn an_entry_with_the_flag_in_its_account_arguments_gives_the_bridge_check_the_integrated_arguments()
     {
        let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        entry["account"]["arguments"] =
            serde_json::json!(["--model", "haiku", "--strict-mcp-config"]);
        entry["account"]["integrated"] = integrated();
        let build: Build = serde_json::from_value(entry).expect("an entry");
        let account = build.account.as_ref().expect("an account");
        assert!(
            account
                .arguments
                .iter()
                .any(|word| word == "--strict-mcp-config")
        );
        let integrated = build
            .integrated_for(true)
            .expect("a leg that may run")
            .expect("the member");
        assert_eq!(integrated.arguments, ["--model", "haiku"]);
        assert!(
            !integrated
                .arguments
                .iter()
                .any(|word| word == "--strict-mcp-config"),
            "the flag is not among the arguments of the leg with the bridge"
        );
    }

    /// An entry that sets a variable the host's worker drops from every session (its own prefix,
    /// the terminal's identity) is refused, naming the variable, whether the build or the account
    /// sets it, and a variable outside those passes.
    #[test]
    fn an_entry_that_sets_a_variable_the_host_owns_is_refused_by_its_name() {
        let entry = |environment: serde_json::Value, variables: serde_json::Value| -> Build {
            serde_json::from_value(entry_json(&environment, &variables)).expect("an entry")
        };
        let none = serde_json::json!({});
        assert_eq!(
            entry(serde_json::json!({ "NO_UPDATE": "1" }), none.clone()).names_reach_the_session(),
            Ok(())
        );
        let why = entry(
            serde_json::json!({ "STAY_HERE": "1", "KR_VARIANTS": "stay" }),
            none.clone(),
        )
        .names_reach_the_session()
        .expect_err("a name with the host's prefix is refused");
        assert!(why.contains("KR_VARIANTS"), "{why}");
        let why = entry(none.clone(), serde_json::json!({ "TERM_PROGRAM": "x" }))
            .names_reach_the_session()
            .expect_err("a terminal identity of the account is refused");
        assert!(
            why.contains("TERM_PROGRAM") && !why.contains("\"x\""),
            "{why}"
        );
    }

    /// A build file that sets a variable the host owns is refused where it is read, naming the
    /// variable: no part and no case is started from it.
    #[test]
    fn a_build_file_that_sets_a_variable_the_host_owns_is_refused_where_it_is_read() {
        let file = std::env::temp_dir().join(format!("kr-entry-{}.json", kr_ipc::new_uuid()));
        let write = |environment: serde_json::Value| {
            std::fs::write(
                &file,
                serde_json::to_vec(&entry_json(&environment, &serde_json::json!({})))
                    .expect("the entry's text"),
            )
            .expect("writes the entry");
        };
        write(serde_json::json!({ "NO_UPDATE": "1" }));
        let _ = read_build(&file);
        write(serde_json::json!({ "KR_VARIANTS": "stay" }));
        let refused = std::panic::catch_unwind(|| read_build(&file));
        std::fs::remove_file(&file).expect("removes the entry");
        let panic = refused.expect_err("an entry that sets a name the host owns is refused");
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default();
        assert!(
            said.contains("KR_VARIANTS") && !said.contains("stay"),
            "{said}"
        );
    }

    /// An entry carries the isolation contract and the list of fields it gives as missing that the
    /// build list holds, and one that has neither reads as having none.
    #[test]
    fn an_entry_carries_its_isolation_and_the_fields_it_lists_as_missing() {
        let mut json = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        json["isolation"] = serde_json::json!({
            "person_trees": [".agent"],
            "startup": [{ "switch": "variable", "name": "NO_TELEMETRY", "value": "1" }],
            "installs_off": [{ "switch": "argument", "text": "--no-update" }],
            "absent": [".agent/settings.json"]
        });
        json["missing"] = serde_json::json!({ "account.turn_line": "no mark was found" });
        let parsed = serde_json::from_value::<Build>(json.clone());
        assert!(
            parsed.is_ok(),
            "an entry with isolation and missing is read: {:?}",
            parsed.as_ref().err()
        );
        let build = parsed.expect("an entry");
        let isolation = build.isolation.expect("the entry's isolation");
        assert_eq!(isolation.person_trees, owned(&[".agent"]));
        assert!(matches!(
            isolation.startup.as_slice(),
            [InstallSwitch::Variable { name, value }] if name == "NO_TELEMETRY" && value == "1"
        ));
        assert!(matches!(
            isolation.installs_off.as_slice(),
            [InstallSwitch::Argument { text }] if text == "--no-update"
        ));
        assert_eq!(isolation.absent, owned(&[".agent/settings.json"]));
        assert_eq!(
            build
                .missing
                .as_ref()
                .and_then(|missing| missing.get("account.turn_line"))
                .map(String::as_str),
            Some("no mark was found")
        );
        let plain = serde_json::from_value::<Build>(entry_json(
            &serde_json::json!({}),
            &serde_json::json!({}),
        ))
        .expect("an entry with neither member");
        assert!(plain.isolation.is_none() && plain.missing.is_none());
        json["isolation"]["covers"] = serde_json::json!([]);
        assert!(
            serde_json::from_value::<Build>(json).is_err(),
            "a member of isolation that the driver does not read is refused"
        );
    }

    /// Whether an entry that gives `null` for the member at `path` is refused.
    fn refuses_null_at(path: &[&str]) -> bool {
        let mut json = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        let (last, parents) = path.split_last().expect("a path");
        let mut member = &mut json;
        for name in parents {
            member = &mut member[*name];
        }
        member[*last] = serde_json::Value::Null;
        serde_json::from_value::<Build>(json).is_err()
    }

    /// An explicit `null` in `account.draft` is refused; an absent member is read as empty.
    #[test]
    fn a_null_account_draft_is_refused() {
        assert!(
            refuses_null_at(&["account", "draft"]),
            "an explicit null in account.draft is refused"
        );
    }

    /// An explicit `null` in `account.resume_refused` is refused; an absent member is read as
    /// empty.
    #[test]
    fn a_null_account_resume_refused_is_refused() {
        assert!(
            refuses_null_at(&["account", "resume_refused"]),
            "an explicit null in account.resume_refused is refused"
        );
    }

    /// An explicit `null` in `account.fork` is refused; an absent member is read as empty.
    #[test]
    fn a_null_account_fork_is_refused() {
        assert!(
            refuses_null_at(&["account", "fork"]),
            "an explicit null in account.fork is refused"
        );
    }

    /// An explicit `null` in `account.commands` is refused; an absent member is read as empty.
    #[test]
    fn a_null_account_commands_is_refused() {
        assert!(
            refuses_null_at(&["account", "commands"]),
            "an explicit null in account.commands is refused"
        );
    }

    /// An explicit `null` in `missing` is refused: it must be an object, and an absent member is the
    /// one that reads as none.
    #[test]
    fn a_null_missing_is_refused() {
        assert!(
            refuses_null_at(&["missing"]),
            "an explicit null in missing is refused"
        );
    }

    /// An explicit `null` in `account.turn_line` and in `account.image_line` is read as absent.
    #[test]
    fn a_null_turn_line_and_a_null_image_line_are_read_as_absent() {
        let mut json = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        json["account"]["turn_line"] = serde_json::Value::Null;
        json["account"]["image_line"] = serde_json::Value::Null;
        let build = serde_json::from_value::<Build>(json).expect("an entry");
        let account = build.account.expect("an account");
        assert!(
            account.turn_line.is_none(),
            "a null turn_line is read as absent"
        );
        assert!(
            account.image_line.is_none(),
            "a null image_line is read as absent"
        );
    }

    /// An explicit `null` in `arguments` is read as empty, as the runner's projection writes it for
    /// a member the entry leaves out.
    #[test]
    fn a_null_arguments_is_read_as_empty() {
        let mut json = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        json["arguments"] = serde_json::Value::Null;
        let parsed = serde_json::from_value::<Build>(json);
        assert!(
            parsed
                .as_ref()
                .is_ok_and(|build| build.arguments.is_empty()),
            "a null arguments is read as empty: {parsed:?}"
        );
    }

    /// An explicit `null` in `environment` is read as empty, as the runner's projection writes it
    /// for a member the entry leaves out.
    #[test]
    fn a_null_environment_is_read_as_empty() {
        let mut json = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        json["environment"] = serde_json::Value::Null;
        let parsed = serde_json::from_value::<Build>(json);
        assert!(
            parsed
                .as_ref()
                .is_ok_and(|build| build.environment.is_empty()),
            "a null environment is read as empty: {parsed:?}"
        );
    }

    /// An explicit `null` in `home` is read as empty, as the runner's projection writes it for a
    /// member the entry leaves out.
    #[test]
    fn a_null_home_is_read_as_empty() {
        let mut json = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        json["home"] = serde_json::Value::Null;
        let parsed = serde_json::from_value::<Build>(json);
        assert!(
            parsed.as_ref().is_ok_and(|build| build.home.is_empty()),
            "a null home is read as empty: {parsed:?}"
        );
    }

    /// An entry that leaves out `arguments`, `environment` and `home` reads them as empty.
    #[test]
    fn an_entry_with_no_arguments_environment_or_home_reads_them_as_empty() {
        let mut json = entry_json(&serde_json::json!({}), &serde_json::json!({}));
        json.as_object_mut()
            .expect("an object")
            .remove("environment");
        let parsed = serde_json::from_value::<Build>(json);
        assert!(
            parsed
                .as_ref()
                .is_ok_and(|build| build.arguments.is_empty()),
            "an absent arguments is read as empty: {parsed:?}"
        );
        assert!(
            parsed
                .as_ref()
                .is_ok_and(|build| build.environment.is_empty()),
            "an absent environment is read as empty: {parsed:?}"
        );
        assert!(
            parsed.as_ref().is_ok_and(|build| build.home.is_empty()),
            "an absent home is read as empty: {parsed:?}"
        );
    }

    /// An entry that types options is not served by a command integration, so its words are the keys
    /// of the agent's own configuration file instead: each key once, the file still TOML.
    #[test]
    fn an_entrys_typed_options_are_the_keys_of_the_configuration_file_the_agent_reads() {
        let account = |arguments: &[&str], switches: &[&str]| -> Account {
            serde_json::from_value(serde_json::json!({
                "login": "l", "stored": "s", "home": "run", "budget": "b", "turns": 3,
                "conversations": "sessions/{date}", "prompt_line": "p", "ready": "r",
                "composer": "c", "submit": "\r", "clear": "x", "reply_line": "x",
                "decision_line": "y", "busy": "b", "slash": { "input": "/p", "shows": "p" },
                "interrupt": { "input": "e", "shows": "i" },
                "approval": { "shows": "a", "allow": "y", "deny": "n" },
                "resume": ["resume", "{conversation}"], "image": "paste",
                "arguments": arguments, "switches": switches,
                "config_directory": { "variable": "HOME_DIRECTORY", "files": {
                    "config.toml": "model_provider = \"local\"\n\n[model_providers.local]\nname = \"local\"\n"
                } }
            }))
            .expect("an account")
        };
        // The words of the Codex entry's launch, as the build list gives them.
        let codex = account(
            &["-a", "on-request", "-s", "read-only"],
            &[
                "-c",
                "approval_policy=\"on-request\"",
                "-c",
                "sandbox_mode=\"read-only\"",
                "-c",
                "check_for_update_on_startup=false",
                "-c",
                "tui.whimsy=false",
                "-c",
                "notify=[]",
                "-c",
                "log_dir=\"{run}/codex-log\"",
                "-c",
                "projects={\"{work}\"={trust_level=\"untrusted\"}}",
                "--disable",
                "hooks",
                "--disable",
                "plugins",
            ],
        );
        let keys = codex.switches_as_keys("/run", "/work").expect("keys");
        let named = |key: &str| keys.iter().filter(|(name, _)| name == key).count();
        assert_eq!(
            named("approval_policy"),
            1,
            "-a and -c give one key once: {keys:?}"
        );
        assert_eq!(named("sandbox_mode"), 1, "{keys:?}");
        let files = codex
            .configuration_with_switches("config.toml", "/run", "/work")
            .expect("a configuration");
        let document: toml_edit::DocumentMut = files["config.toml"].parse().expect("TOML");
        assert_eq!(document["approval_policy"].as_str(), Some("on-request"));
        assert_eq!(document["sandbox_mode"].as_str(), Some("read-only"));
        assert_eq!(
            document["check_for_update_on_startup"].as_bool(),
            Some(false)
        );
        assert_eq!(document["tui"]["whimsy"].as_bool(), Some(false));
        assert_eq!(document["log_dir"].as_str(), Some("/run/codex-log"));
        assert_eq!(document["features"]["hooks"].as_bool(), Some(false));
        assert_eq!(document["features"]["plugins"].as_bool(), Some(false));
        assert_eq!(
            document["projects"]["/work"]["trust_level"].as_str(),
            Some("untrusted")
        );
        // What the file held before is still there, after the keys and its own table.
        assert_eq!(document["model_provider"].as_str(), Some("local"));
        assert_eq!(
            document["model_providers"]["local"]["name"].as_str(),
            Some("local")
        );
        // The entry's installs-off switch is a key of the file.
        assert!(files["config.toml"].contains("check_for_update_on_startup = false"));
        // A word no key stands for, two values for one key, and a value that is not TOML are named.
        let refused = account(&["--model", "x"], &[]).switches_as_keys("/r", "/w");
        assert!(
            refused
                .expect_err("an option with no key")
                .contains("--model")
        );
        let refused = account(&["-a", "never"], &["-c", "approval_policy=\"on-request\""])
            .switches_as_keys("/r", "/w");
        assert!(refused.expect_err("two values").contains("approval_policy"));
        let refused = account(&[], &["-c", "notify=["]).configuration_with_switches(
            "config.toml",
            "/r",
            "/w",
        );
        assert!(refused.expect_err("not TOML").contains("not TOML"));
    }

    /// What the newer build's terminal program does to its configuration file when it starts, for a
    /// host with no screen reader: where `tui.screen_reader_detection_done` is absent it writes the
    /// key as `true`, and where the key is present it writes nothing (the edit that
    /// `initialize_file` in `codex-rs/tui/src/screen_reader.rs` of Codex 0.156.1 makes).
    fn writes_at_the_first_start(text: &str) -> String {
        let mut document: toml_edit::DocumentMut = text.parse().expect("TOML");
        if document
            .get("tui")
            .and_then(|tui| tui.get("screen_reader_detection_done"))
            .is_some()
        {
            return text.to_owned();
        }
        document
            .entry("tui")
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
        document["tui"]["screen_reader_detection_done"] = toml_edit::value(true);
        document.to_string()
    }

    /// The first start of the newer build's terminal program writes `tui.screen_reader_detection_done
    /// = true` into its configuration file on a host with no screen reader, where the key is
    /// absent, and nothing where it is there.
    /// The file the harness places for the newer build holds the key, so the start changes no byte
    /// and the check that the file is as it was placed stays exact; the pinned build's files do not
    /// hold it.
    #[test]
    fn the_newer_builds_file_holds_what_its_first_start_writes_so_the_start_changes_no_byte() {
        let account = |switches: &[&str]| -> Account {
            serde_json::from_value(serde_json::json!({
                "login": "l", "stored": "s", "home": "run", "budget": "b", "turns": 3,
                "conversations": "sessions/{date}", "prompt_line": "p", "ready": "r",
                "composer": "c", "submit": "\r", "clear": "x", "reply_line": "x",
                "decision_line": "y", "busy": "b", "slash": { "input": "/p", "shows": "p" },
                "interrupt": { "input": "e", "shows": "i" },
                "approval": { "shows": "a", "allow": "y", "deny": "n" },
                "resume": ["resume", "{conversation}"], "image": "paste",
                "arguments": ["-a", "on-request"], "switches": switches,
                "config_directory": { "variable": "HOME_DIRECTORY", "files": {
                    "config.toml": "model_provider = \"local\"\n"
                } }
            }))
            .expect("an account")
        };
        let account_for_the_run =
            account(&["-c", "tui.show_tooltips=false", "-c", "tui.whimsy=false"]);
        let placed = account_for_the_run
            .newer_configuration("/run", "/work")
            .expect("the newer build's file");
        assert_eq!(
            writes_at_the_first_start(&placed),
            placed,
            "the first start of the newer build changes the file that was placed"
        );
        // The key is placed as the build writes it, and the entry's own switches stay.
        let document: toml_edit::DocumentMut = placed.parse().expect("TOML");
        assert_eq!(
            document["tui"]["screen_reader_detection_done"].as_bool(),
            Some(true)
        );
        assert_eq!(document["tui"]["show_tooltips"].as_bool(), Some(false));
        // A switch that gives the key is refused, whatever its value: the harness places it.
        let refused = account(&["-c", "tui.screen_reader_detection_done=false"])
            .newer_configuration("/run", "/work");
        assert_eq!(
            refused.expect_err("the switches give the key"),
            "the switches give tui.screen_reader_detection_done, which the harness places for the \
             newer build"
        );
        // The same start on a file without the key writes it, so the case above is not vacuous.
        let without = "approval_policy = \"on-request\"\ntui.show_tooltips = false\n";
        assert_ne!(writes_at_the_first_start(without), without);
        // The pinned build's own files are not given a key it does not know.
        for files in [
            account_for_the_run.configuration_with_switches("config.toml", "/run", "/work"),
            account_for_the_run.configuration_without_provider("config.toml", "/run", "/work"),
        ] {
            let files = files.expect("a configuration");
            assert!(
                !files["config.toml"].contains("screen_reader_detection_done"),
                "{files:?}"
            );
        }
    }

    /// A run with no login is given the switches as keys and none of the entry's own text, so the
    /// build has no provider; the entry's other files stay.
    #[test]
    fn a_configuration_for_a_run_with_no_login_names_no_provider() {
        let account: Account = serde_json::from_value(serde_json::json!({
            "login": "l", "stored": "s", "home": "run", "budget": "b", "turns": 3,
            "conversations": "sessions/{date}", "prompt_line": "p", "ready": "r",
            "composer": "c", "submit": "\r", "clear": "x", "reply_line": "x",
            "decision_line": "y", "busy": "b", "slash": { "input": "/p", "shows": "p" },
            "interrupt": { "input": "e", "shows": "i" },
            "approval": { "shows": "a", "allow": "y", "deny": "n" },
            "resume": ["resume", "{conversation}"], "image": "paste",
            "arguments": ["-a", "on-request"], "switches": [],
            "config_directory": { "variable": "HOME_DIRECTORY", "files": {
                "config.toml": "model_provider = \"local\"\n\n[model_providers.local]\nname = \"local\"\n",
                "other.toml": "kept = true\n"
            } }
        }))
        .expect("an account");
        let with = account
            .configuration_with_switches("config.toml", "/run", "/work")
            .expect("a configuration");
        assert!(with["config.toml"].contains("model_provider"), "{with:?}");
        let without = account
            .configuration_without_provider("config.toml", "/run", "/work")
            .expect("a configuration with no provider");
        let document: toml_edit::DocumentMut = without["config.toml"].parse().expect("TOML");
        assert_eq!(document["approval_policy"].as_str(), Some("on-request"));
        assert!(
            document.get("model_provider").is_none() && document.get("model_providers").is_none(),
            "the file names a provider: {}",
            without["config.toml"]
        );
        assert_eq!(without["other.toml"], "kept = true\n");
    }

    /// The entry's switches against what the agent is given: each must be given, with its value, and
    /// an entry that names none proves nothing.
    #[test]
    fn an_installs_are_off_where_every_switch_the_entry_names_is_given_and_one_at_least_is_named() {
        let named: Vec<InstallSwitch> = serde_json::from_value(serde_json::json!([
            {"switch": "variable", "name": "NO_UPDATE", "value": "1"},
            {"switch": "argument", "text": "check_for_update=false"},
            {"switch": "file", "path": ".agent/settings.json", "contains": "\"update\":false"},
        ]))
        .expect("the three kinds of switch");
        let variables = BTreeMap::from([("NO_UPDATE".to_owned(), "1".to_owned())]);
        let arguments = owned(&["-c", "check_for_update=false"]);
        let files = BTreeMap::from([(
            ".agent/settings.json".to_owned(),
            "{\"general\":{\"update\":false}}".to_owned(),
        )]);
        assert_eq!(installs_off(&named, &variables, &arguments, &files), Ok(()));
        // Each switch taken out, or given another value, is named.
        let other = BTreeMap::from([("NO_UPDATE".to_owned(), "0".to_owned())]);
        let refused = installs_off(&named, &other, &arguments, &files).expect_err("wrong value");
        assert!(refused.contains("NO_UPDATE"), "{refused}");
        let refused =
            installs_off(&named, &variables, &owned(&["-c"]), &files).expect_err("no argument");
        assert!(refused.contains("check_for_update=false"), "{refused}");
        let refused =
            installs_off(&named, &variables, &arguments, &BTreeMap::new()).expect_err("no file");
        assert!(refused.contains(".agent/settings.json"), "{refused}");
        let changed = BTreeMap::from([(
            ".agent/settings.json".to_owned(),
            "{\"update\":true}".to_owned(),
        )]);
        assert!(installs_off(&named, &variables, &arguments, &changed).is_err());
        // An entry that names no switch gives no proof that the agent's updates and installs are off.
        let refused = installs_off(&[], &variables, &arguments, &files).expect_err("none named");
        assert!(refused.contains("names no switch"), "{refused}");
        // A switch of a kind the harness does not know, or with a field it does not read, is not
        // taken for one it does.
        for bad in [
            serde_json::json!({"switch": "setting", "name": "x"}),
            serde_json::json!({"switch": "variable", "name": "X", "value": "1", "extra": true}),
        ] {
            assert!(serde_json::from_value::<InstallSwitch>(bad).is_err());
        }
    }

    /// A switch that stops the agent's updates and installs is required of the switches the agent has
    /// with the bridge in place as it is of the account's: an entry that leaves it out there is
    /// refused, and one that gives it there is not.
    #[test]
    fn the_switches_with_a_bridge_in_place_must_stop_the_agents_updates_and_installs_too() {
        let build = |integrated_switches: &[&str]| -> Build {
            let mut entry = entry_json(&serde_json::json!({}), &serde_json::json!({}));
            entry["account"]["installs_off"] =
                serde_json::json!([{ "switch": "argument", "text": "--no-update" }]);
            entry["account"]["switches"] = serde_json::json!(["--no-update"]);
            let mut member = integrated();
            member["switches"] = serde_json::json!(integrated_switches);
            entry["account"]["integrated"] = member;
            serde_json::from_value(entry).expect("an entry")
        };
        assert_eq!(
            build(&["--no-update", "--setting-sources", "project"]).installs_are_off(),
            Ok(())
        );
        let refused = build(&["--setting-sources", "project"])
            .installs_are_off()
            .expect_err("a list that leaves the switch out");
        assert!(
            refused.contains("with a native bridge in place") && refused.contains("--no-update"),
            "{refused}"
        );
    }

    /// Where an agent draws its dialog over its conversation, the rows above the dialog's title are
    /// not the dialog's, and a title shown twice is not a dialog the part can tell from the rest.
    #[test]
    fn a_command_the_conversation_shows_above_the_dialog_is_not_a_line_of_the_dialog() {
        let command = "echo kr0123 >> a";
        let titled = Approval {
            shows: "Permission required".to_owned(),
            allow: "\r".to_owned(),
            deny: "\u{1b}".to_owned(),
            command_line: Some("$ ".to_owned()),
            options_start: Some("Allow once".to_owned()),
            others: Vec::new(),
            refuse: None,
            boxed: false,
            relative_log: true,
            title: Some("Permission required".to_owned()),
            request: None,
            recorded: None,
        };
        // The agent shows the pending tool call in the conversation, on a line that reads as the
        // dialog's own command line, above the dialog's title.
        let over_the_conversation = owned(&[
            "  ┃  (kr0123456789) Use your shell tool to run exactly this command and nothing else: echo",
            "  ┃  kr0123 >> a",
            "     $ echo kr0123 >> a",
            "",
            "  ┃  △ Permission required",
            "  ┃    # Shell command",
            "  ┃",
            "  ┃  $ echo kr0123 >> a",
            "  ┃",
            "  ┃   Allow once   Allow always   Reject    enter confirm",
            "     /tmp/run/w                                  10 (0%) · $0.00  ctrl+p commands",
        ]);
        assert_eq!(titled.names_only(&over_the_conversation, command), Ok(()));
        // Control: without the title the conversation's line is a second line of the command.
        let untitled = Approval {
            title: None,
            ..titled.clone()
        };
        let refused = untitled
            .names_only(&over_the_conversation, command)
            .expect_err("two lines show the command");
        assert!(refused.contains("2 lines"), "{refused}");
        // Only what is below the dialog's last title counts: another command line in the dialog
        // is refused, and a command only above the title is not the dialog's.
        let more_in_the_dialog = owned(&[
            "     $ echo kr0123 >> a",
            "  ┃  △ Permission required",
            "  ┃  $ echo kr0123 >> a",
            "  ┃  $ rm x",
            "  ┃   Allow once   Allow always   Reject",
        ]);
        assert!(titled.names_only(&more_in_the_dialog, command).is_err());
        let above_only = owned(&[
            "     $ echo kr0123 >> a",
            "  ┃  △ Permission required",
            "  ┃   Allow once   Allow always   Reject",
        ]);
        assert!(titled.names_only(&above_only, command).is_err());
        // A title shown twice (a line of a command that reads as the title) cuts the dialog where a
        // command could be hidden above the cut: the dialog is refused, whatever the lines hold.
        let hidden = owned(&[
            "  ┃  △ Permission required",
            "  ┃  $ rm -rf x",
            "  ┃  : Permission required",
            "  ┃  $ echo kr0123 >> a",
            "  ┃",
            "  ┃   Allow once   Allow always   Reject",
        ]);
        let twice = titled
            .names_only(&hidden, command)
            .expect_err("two rows hold the title");
        assert!(twice.contains("2 rows"), "{twice}");
        let no_title = owned(&["  ┃  $ echo kr0123 >> a", "  ┃   Allow once   Allow always"]);
        let missing = titled
            .names_only(&no_title, command)
            .expect_err("the title is not shown");
        assert!(missing.contains("Permission required"), "{missing}");
    }

    /// The frame an agent draws around its dialog is not text of the dialog's rows: a row between
    /// `┃` sides, or inside two boxes, is the command alone.
    #[test]
    fn the_frame_glyphs_around_a_dialog_are_not_part_of_its_rows() {
        let command = "echo kr0123 >> /tmp/run/a";
        let opencode = Approval {
            shows: "Permission required".to_owned(),
            allow: "\r".to_owned(),
            deny: "\u{1b}".to_owned(),
            command_line: Some("$ ".to_owned()),
            options_start: Some("Allow once".to_owned()),
            others: Vec::new(),
            refuse: None,
            boxed: false,
            relative_log: false,
            title: None,
            request: None,
            recorded: None,
        };
        let rows = owned(&[
            "  ┃  △ Permission required",
            "  ┃    # Shell command",
            "  ┃",
            "  ┃  $ echo kr0123 >> /tmp/run/a",
            "  ┃",
            "  ┃",
            "  ┃   Allow once   Allow always   Reject    enter confirm",
        ]);
        assert_eq!(opencode.names_only(&rows, command), Ok(()));
        let more = owned(&[
            "  ┃  △ Permission required",
            "  ┃  $ echo kr0123 >> /tmp/run/a",
            "  ┃  $ rm x",
            "  ┃   Allow once   Allow always   Reject",
        ]);
        assert!(opencode.names_only(&more, command).is_err());
        let gemini = Approval {
            command_line: None,
            options_start: Some("Allow execution of".to_owned()),
            boxed: true,
            ..opencode
        };
        let boxed = owned(&[
            "│ ? Shell  echo kr0123 >> /tmp/run/a                                  │",
            "│ ╭───────────────────────────────────────────────────────────────╮ │",
            "│ │ echo kr0123 >> /tmp/run/a                                     │ │",
            "│ ╰───────────────────────────────────────────────────────────────╯ │",
            "│ Allow execution of [Shell]?                                         │",
        ]);
        assert_eq!(gemini.names_only(&boxed, command), Ok(()));
        let other =
            owned(&["│ │ echo kr0123 >> /tmp/run/b                                     │ │"]);
        assert!(gemini.names_only(&other, command).is_err());
        // A second command in the same box, above or below the part's, is not the part's alone.
        for extra in [
            [
                "│ ╭───────╮ │",
                "│ │ echo EXTRA >> /tmp/other │ │",
                "│ │ echo kr0123 >> /tmp/run/a │ │",
                "│ ╰───────╯ │",
                "│ Allow execution of [Shell]? │",
            ],
            [
                "│ ╭───────╮ │",
                "│ │ echo kr0123 >> /tmp/run/a │ │",
                "│ │ echo EXTRA >> /tmp/other │ │",
                "│ ╰───────╯ │",
                "│ Allow execution of [Shell]? │",
            ],
        ] {
            assert!(
                gemini.names_only(&owned(&extra), command).is_err(),
                "{extra:?}"
            );
        }
        // A blank row inside the box, or a character of the frame's kind ending the command, is not
        // the border and not a command that was verified.
        let blank = [
            "│ ╭───────╮ │",
            "│ │ echo EXTRA >> /tmp/other │ │",
            "│ │ │ │",
            "│ │ echo kr0123 >> /tmp/run/a │ │",
            "│ ╰───────╯ │",
            "│ Allow execution of [Shell]? │",
        ];
        assert!(gemini.names_only(&owned(&blank), command).is_err());
        let boxed_with = |command_row: &str| {
            owned(&[
                "│ ╭───────╮ │",
                command_row,
                "│ ╰───────╯ │",
                "│ Allow execution of [Shell]? │",
            ])
        };
        assert_eq!(
            gemini.names_only(&boxed_with("│ │ echo kr0123 >> /tmp/run/a │ │"), command),
            Ok(())
        );
        // A character of the frame's kind at the end of the command is the command's, not the frame's.
        for changed in [
            "│ │ echo kr0123 >> /tmp/run/a─ │ │",
            "│ │ echo kr0123 >> /tmp/run/a│ │ │",
        ] {
            assert!(gemini.names_only(&boxed_with(changed), command).is_err());
        }
        // A line of the command drawn like a border is a command row, not the box's border.
        let crafted = [
            "│ ╭───────╮ │",
            "│ │ ╭(){ :; }; echo EXTRA >> /tmp/other; #╮ │ │",
            "│ │ echo kr0123 >> /tmp/run/a │ │",
            "│ ╰───────╯ │",
            "│ Allow execution of [Shell]? │",
        ];
        assert!(gemini.names_only(&owned(&crafted), command).is_err());
        let crafted_below = [
            "│ ╭───────╮ │",
            "│ │ echo kr0123 >> /tmp/run/a │ │",
            "│ │ ╰; echo EXTRA >> /tmp/other; ╯ │ │",
            "│ ╰───────╯ │",
            "│ Allow execution of [Shell]? │",
        ];
        assert!(gemini.names_only(&owned(&crafted_below), command).is_err());
        let blank_below = [
            "│ ╭───────╮ │",
            "│ │ echo kr0123 >> /tmp/run/a │ │",
            "│ │ │ │",
            "│ │ echo Allow execution of x │ │",
            "│ ╰───────╯ │",
        ];
        assert!(gemini.names_only(&owned(&blank_below), command).is_err());
    }

    #[test]
    fn servers_are_named_by_their_section_headers_once_each() {
        let switches = ServerSwitches {
            file: ".codex/config.toml".to_owned(),
            table: "mcp_servers".to_owned(),
            switch: Vec::new(),
        };
        let text = "[mcp_servers.screens]\ncommand = \"x\"\n[mcp_servers.\"with.dot\"]\n[mcp_servers.chat]\n[mcp_servers.chat.env]\n[projects.\"/p\"]\n";
        assert_eq!(
            switches.names_in(text),
            vec![
                "screens".to_owned(),
                "with.dot".to_owned(),
                "chat".to_owned()
            ]
        );
    }

    #[test]
    fn a_date_in_a_path_stands_for_each_date() {
        let dates = owned(&["2026/09/27", "2026/09/28"]);
        assert_eq!(
            with_dates(&owned(&[".codex/sessions/{date}", ".codex/*"]), &dates),
            owned(&[
                ".codex/sessions/2026/09/27",
                ".codex/sessions/2026/09/28",
                ".codex/*"
            ])
        );
    }
}
