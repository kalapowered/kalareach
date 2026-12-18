//! The steps of `kr setup`, which of them run, what each one came to, and the record that later
//! commands read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use serde::{Deserialize, Serialize};

use super::steps::NEEDS_A_HOST;

/// One step of the guided run. The steps run in the order they are listed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// Read the system, the program store and whether Git is there.
    Check,
    /// Put `kr` on the search path.
    Path,
    /// Add the shell entry.
    Shell,
    /// Choose how the host starts.
    Startup,
    /// Join the network.
    Network,
    /// Start the host's daemon.
    Start,
    /// Start the host when the person signs in.
    Login,
    /// Start the host when the system starts, where it can.
    Boot,
    /// Keep the person's service manager running after the last sign-out, so that the boot start
    /// works.
    Linger,
    /// Keep a laptop awake while an agent works.
    Power,
    /// Make each new window of the terminal programs found here a session.
    Terminals,
    /// Connect the agents found on the search path.
    Agents,
    /// Sign this computer in to a KalaReach account, which the relay needs to serve it.
    Account,
    /// Pair the first phone.
    Pair,
}

impl Step {
    /// Every step, in the order they run.
    pub const ALL: [Self; 14] = [
        Self::Check,
        Self::Path,
        Self::Shell,
        Self::Startup,
        Self::Network,
        Self::Start,
        Self::Login,
        Self::Boot,
        Self::Linger,
        Self::Power,
        Self::Terminals,
        Self::Agents,
        Self::Account,
        Self::Pair,
    ];

    /// The answer that `--yes` and `--json` give for this step. A step that makes the host start by
    /// itself, or changes the computer's power policy, has the answer no: it is done in a terminal,
    /// after the list, or by the person's own command. So has the step that makes each new window a
    /// session: it depends on the start at sign-in, which these runs do not take, so with them it
    /// would only ever say that it needs it.
    #[must_use]
    pub const fn default_yes(self) -> bool {
        !matches!(
            self,
            Self::Login | Self::Boot | Self::Linger | Self::Power | Self::Terminals
        )
    }

    /// The name `--skip` takes and `setup.json` records.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Path => "path",
            Self::Shell => "shell",
            Self::Startup => "startup",
            Self::Network => "network",
            Self::Login => "login",
            Self::Start => "start",
            Self::Boot => "boot",
            Self::Linger => "linger",
            Self::Power => "power",
            Self::Terminals => "terminals",
            Self::Agents => "agents",
            Self::Account => "account",
            Self::Pair => "pair",
        }
    }

    /// The step a `--skip` name stands for.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.id() == id)
    }

    /// What the step is called in the run.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Check => "Check this system",
            Self::Path => "Put kr on your search path",
            Self::Shell => "Set up the shell entry",
            Self::Startup => "Choose how the host starts",
            Self::Network => "Join the network",
            Self::Login => "Start the host when you sign in",
            Self::Start => "Start the host",
            Self::Boot => "Start the host when the system starts",
            Self::Linger => "Keep your service manager running after you sign out",
            Self::Power => "Keep this computer awake while an agent works",
            Self::Terminals => "Open new terminal windows as sessions",
            Self::Agents => "Connect your agents",
            Self::Account => "Sign this computer in",
            Self::Pair => "Pair your phone",
        }
    }
}

/// What an outcome says, and the commands that go with it. The closing's list is made from the
/// commands alone: an outcome whose words name commands carries those commands, in the order that
/// the words name them. The one way to make words that name commands is [`Words::naming`], which
/// takes the sentence and the commands that it names as acts still to do.
#[derive(Clone, Debug)]
pub struct Words {
    /// What the step line says after the outcome's word, where it says anything: a step whose own
    /// lines said it has none.
    text: Option<Shown>,
    /// What to run next, in the order of the words. Only the commands that the words name as acts
    /// still to do: a command that the words name as something already done is not in it. A command
    /// is a [`Shown`], so that one that holds a number made for this run (a user's number) is as
    /// much a command as a fixed one.
    next: Vec<Shown>,
    /// Whether the step changed something before it ended as it did.
    changed: bool,
    /// Whether an act of the step failed while the step went on: the run then fails, whatever word
    /// the step's outcome has.
    failed: bool,
    /// What the run's document adds for the step where the step line adds nothing: which act failed.
    entry: Option<Shown>,
    /// Whether the words report what is wrong with the service definition's file.
    definition: bool,
}

impl Words {
    const fn of(text: Option<Shown>, next: Vec<Shown>) -> Self {
        Self {
            text,
            next,
            changed: false,
            failed: false,
            entry: None,
            definition: false,
        }
    }

    /// Words that name no command to run.
    #[must_use]
    pub const fn plain(text: Shown) -> Self {
        Self::of(Some(text), Vec::new())
    }

    /// The words of an outcome that names commands: the sentence, and the commands that it names
    /// as acts still to do, in the order that it names them. A command that the sentence names as
    /// an act already done is not among them. A command is a `&'static str` or a [`Shown`], so
    /// that one that holds a number made for this run is as much a command as a fixed one.
    #[must_use]
    pub fn naming<I>(text: Shown, next: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<Shown>,
    {
        Self::of(Some(text), next.into_iter().map(Into::into).collect())
    }

    /// The outcome of a step whose lines each said their own words and commands: the step line adds
    /// `text`, where it adds any, and the commands are those that the lines named.
    #[must_use]
    pub const fn of_lines(text: Option<Shown>, next: Vec<Shown>) -> Self {
        Self::of(text, next)
    }

    /// Words that say what is wrong, with the setup again as the one command to run once it is put
    /// right.
    #[must_use]
    pub fn then_setup(text: Shown) -> Self {
        Self::of(
            Some(shown!("{}. Then run `{}` again.", text, "kr setup")),
            vec![Shown::said("kr setup")],
        )
    }

    /// The words of a step that needs a running host and has none: the host's restart, then the
    /// setup again.
    #[must_use]
    pub fn host_waiting() -> Self {
        Self::of(
            Some(Shown::said(NEEDS_A_HOST)),
            vec![Shown::said("kr host restart"), Shown::said("kr setup")],
        )
    }

    /// These words for a step that changed something before it ended as it did.
    #[must_use]
    pub const fn after_a_change(mut self) -> Self {
        self.changed = true;
        self
    }

    /// These words for a step in which an act failed, with what the run's document says of it.
    #[must_use]
    pub fn after_a_failure(mut self, entry: Shown) -> Self {
        self.failed = true;
        self.entry = Some(entry);
        self
    }

    /// These words as the report of what is wrong with the service definition's file.
    #[must_use]
    pub const fn about_the_definition(mut self) -> Self {
        self.definition = true;
        self
    }

    /// Whether an act of the step failed while the step went on.
    #[must_use]
    pub const fn failed(&self) -> bool {
        self.failed
    }

    /// What the run's document adds for the step where the step line adds nothing.
    #[must_use]
    pub const fn entry(&self) -> Option<&Shown> {
        self.entry.as_ref()
    }

    /// What the step line says after the outcome's word.
    #[must_use]
    pub const fn text(&self) -> Option<&Shown> {
        self.text.as_ref()
    }

    /// What the step line says after the outcome's word, as text; nothing where it says nothing.
    #[must_use]
    pub fn said(&self) -> String {
        self.text
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    /// What to run next, in the order of the words.
    #[must_use]
    pub fn next(&self) -> &[Shown] {
        &self.next
    }

    /// Whether the step changed something before it ended as it did.
    #[must_use]
    pub const fn changed(&self) -> bool {
        self.changed
    }
}

/// What one step came to.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// The step changed something, and said what.
    Done,
    /// The step found its work already done and changed nothing.
    AlreadyDone,
    /// The person named the step in `--skip`.
    Skipped,
    /// The run took no step of this kind: `--yes` and `--json` answer no for a step that makes the
    /// host start by itself or changes the computer's power policy.
    Declined,
    /// The step had nothing to work on: it does not apply here.
    NotNeeded,
    /// The start choice found a service definition that is not right and left its report to the boot
    /// step: a mark that stands until the boot step's result reports the word or cures the file.
    LeftToBoot,
    /// The person's own choice stands, and setup leaves it as it is.
    Kept,
    /// An earlier setup made this work and it is absent now: the run leaves it off. The words say
    /// what to run to make it again.
    LeftOff(Words),
    /// The state could not be read, so nothing was changed. The words say what to run.
    CouldNotRead(Words),
    /// A part of the step was done, and another part could not be read or finish (one agent was
    /// connected and the other's status could not be read): the run took the step, so the record
    /// and the notice follow it, and 'ready' does not stand. The commands are those for the other
    /// part.
    PartlyDone(Words),
    /// The step needs an act that setup can never see done, so it cannot tell when the work stands:
    /// the words say the act. The step is no unfinished step of the closing, which names no command
    /// for it and takes no ready line away.
    ByHand(Words),
    /// The step could not finish yet, and says what to run later. The run still succeeds.
    Pending(Words),
    /// The step could not finish, and something else must be put right first: the words name that
    /// first step. The run still succeeds, and what the step's own command would do next fails
    /// until the first step is done.
    Blocked(Words),
    /// The step failed. The run fails.
    Failed(Words),
    /// The run refused to start, and nothing was changed.
    Refused(Shown),
}

impl Outcome {
    /// The word that names the outcome in the run and in `--json`.
    #[must_use]
    pub const fn word(&self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::AlreadyDone => "already done",
            Self::Skipped => "skipped",
            Self::Declined => "declined",
            Self::NotNeeded | Self::LeftToBoot => "nothing to do",
            Self::Kept => "kept",
            Self::LeftOff(_) => "left off",
            Self::CouldNotRead(_) => "could not read",
            Self::PartlyDone(_) => "partly done",
            Self::ByHand(_) => "by hand",
            Self::Pending(_) | Self::Blocked(_) => "not done yet",
            Self::Failed(_) => "failed",
            Self::Refused(_) => "refused",
        }
    }

    /// The words of the outcome, with the commands that go with them, where it has any.
    #[must_use]
    pub const fn words(&self) -> Option<&Words> {
        match self {
            Self::LeftOff(words)
            | Self::CouldNotRead(words)
            | Self::PartlyDone(words)
            | Self::ByHand(words)
            | Self::Pending(words)
            | Self::Blocked(words)
            | Self::Failed(words) => Some(words),
            _ => None,
        }
    }

    /// What the outcome adds to its word, where it adds anything.
    #[must_use]
    pub const fn detail(&self) -> Option<&Shown> {
        match self {
            Self::Refused(reason) => Some(reason),
            _ => match self.words() {
                Some(words) => words.text(),
                None => None,
            },
        }
    }

    /// What the run's document says of the step: the step line's words, or, where the line adds
    /// none, which act failed.
    #[must_use]
    pub const fn entry(&self) -> Option<&Shown> {
        match self.detail() {
            Some(detail) => Some(detail),
            None => match self.words() {
                Some(words) => words.entry(),
                None => None,
            },
        }
    }

    /// Whether the outcome fails the run: a step that failed, a run that was refused, and a step
    /// that went on in part while an act of it failed.
    #[must_use]
    pub const fn fails(&self) -> bool {
        match self {
            Self::Failed(_) | Self::Refused(_) => true,
            _ => match self.words() {
                Some(words) => words.failed(),
                None => false,
            },
        }
    }

    /// Whether the step's work stands after this outcome.
    #[must_use]
    pub const fn holds(&self) -> bool {
        matches!(self, Self::Done | Self::AlreadyDone)
    }

    /// Whether the step changed something, whatever it came to in the end: a step that wrote one
    /// file and failed at the second changed something.
    #[must_use]
    pub const fn changed(&self) -> bool {
        match self {
            Self::Done | Self::PartlyDone(_) => true,
            _ => match self.words() {
                Some(words) => words.changed(),
                None => false,
            },
        }
    }

    /// Whether the step is left unfinished: it could not finish, could not read its state, or failed.
    /// A step that was skipped, kept, left off, not applicable or done by hand is not. An unfinished
    /// outcome always carries a command, so the closing has a line for it.
    #[must_use]
    pub const fn unfinished(&self) -> bool {
        matches!(
            self,
            Self::Pending(_)
                | Self::Blocked(_)
                | Self::CouldNotRead(_)
                | Self::PartlyDone(_)
                | Self::Failed(_)
        )
    }

    /// Whether the outcome of the boot step reports the service definition's word. A left-off line
    /// that says what is wrong with the file is not counted here: [`Self::carries_the_definition`]
    /// counts it.
    #[must_use]
    pub const fn tells_the_definition(&self) -> bool {
        match self {
            Self::Done | Self::AlreadyDone => true,
            Self::Pending(words) => words.definition,
            _ => false,
        }
    }

    /// Whether the outcome is a left-off line that says what is wrong with the service definition's
    /// file.
    #[must_use]
    pub const fn carries_the_definition(&self) -> bool {
        match self {
            Self::LeftOff(words) => words.definition,
            _ => false,
        }
    }
}

/// Whether the mark of the start choice stands: it left a service definition's word to the boot
/// step, and the boot step's result neither reports the word nor cures the file.
#[must_use]
pub fn definition_unreported(results: &[(Step, Outcome)]) -> bool {
    let left = results
        .iter()
        .any(|(step, outcome)| *step == Step::Startup && matches!(outcome, Outcome::LeftToBoot));
    left && !results
        .iter()
        .any(|(step, outcome)| *step == Step::Boot && outcome.tells_the_definition())
}

/// The closing's list of what to run: the commands of each unfinished step's outcome, in the steps'
/// order, a command that several steps share once. It reads the outcomes' own commands: a step that
/// was skipped or kept adds none. A mark that stands adds `kr host startup`.
#[must_use]
pub fn next_commands(results: &[(Step, Outcome)]) -> Vec<Shown> {
    let marked = definition_unreported(results);
    let mut list: Vec<Shown> = Vec::new();
    for (_, outcome) in results {
        let commands = if outcome.unfinished() {
            outcome
                .words()
                .map_or(Vec::new(), |words| words.next().to_vec())
        } else if (marked && matches!(outcome, Outcome::LeftToBoot))
            || outcome.carries_the_definition()
        {
            vec![Shown::said("kr host startup")]
        } else {
            Vec::new()
        };
        for command in commands {
            if !list.contains(&command) {
                list.push(command);
            }
        }
    }
    list
}

/// Whether a step of this run changed something: only then does the run keep a record. Named limit:
/// work that setup finds done enters the record only in a run where another step is done. The check
/// changes nothing, so it never counts, and a step that found its work done, or that was skipped
/// or left pending, ran nothing. A step counts whatever it came to in the end.
#[must_use]
pub fn acted(results: &[(Step, Outcome)]) -> bool {
    results
        .iter()
        .any(|(step, outcome)| *step != Step::Check && outcome.changed())
}

/// Whether the run took a step: a step other than the check changed something, or failed. A step
/// that leaves a profile or an agent off can still change another in the same run.
#[must_use]
pub fn took_a_step(results: &[(Step, Outcome)]) -> bool {
    results.iter().any(|(step, outcome)| {
        *step != Step::Check && (outcome.changed() || matches!(outcome, Outcome::Failed(_)))
    })
}

/// Which steps run, and whether the run takes a prompt.
#[derive(Clone, Debug)]
pub struct Plan {
    skipped: Vec<Step>,
    yes: bool,
}

impl Plan {
    /// Reads the `--skip` names and `--yes`.
    ///
    /// # Errors
    ///
    /// Refuses a name that is not a step, and says which names are.
    pub fn new(skip: &[String], yes: bool) -> Result<Self, Shown> {
        let mut skipped = Vec::new();
        for name in skip {
            match Step::from_id(name) {
                Some(step) => skipped.push(step),
                None => {
                    return Err(Shown::said(
                        "--skip names something that is not a step; the steps are check, path, \
                         shell, startup, network, start, login, boot, linger, power, terminals, \
                         agents, account and pair",
                    ));
                }
            }
        }
        Ok(Self { skipped, yes })
    }

    /// Whether the person skipped `step`.
    #[must_use]
    pub fn skips(&self, step: Step) -> bool {
        self.skipped.contains(&step)
    }

    /// Whether this run takes `step` at all. A run in a terminal takes every step that the person
    /// did not skip: the person saw the list and pressed Enter. A run with `--yes` or `--json`
    /// answers as it always did: no for a step that makes the host start by itself, or that
    /// changes the computer's power policy.
    #[must_use]
    pub const fn takes(&self, step: Step) -> bool {
        !self.yes || step.default_yes()
    }

    /// Whether the run takes no prompt: the steps that a run takes by default run, and the opening
    /// shows no list and asks nothing.
    #[must_use]
    pub const fn yes(&self) -> bool {
        self.yes
    }
}

/// What setup recorded in the state directory: the steps whose work stands, and the files that
/// hold the search path block. It is a summary for the person and for "already done"; no removal
/// works from it, because each integration keeps a record of its own.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The record's format.
    #[serde(default)]
    pub version: u32,
    /// The steps whose work stands, each with the word of its outcome.
    #[serde(default)]
    pub steps: BTreeMap<String, String>,
    /// The files that hold the search path block.
    #[serde(default)]
    pub path_files: Vec<PathBuf>,
}

/// What reading the record found.
pub enum Loaded {
    /// No record is there.
    Absent,
    /// A record of this format.
    Found(Record),
    /// A record that a newer `kr` wrote, with its version: setup does not rewrite it.
    Newer(u32),
    /// A record larger than setup reads, and why it is left: its version cannot be read, so it can
    /// be a newer one, and setup does not use or rewrite it.
    Large(Shown),
    /// A record that cannot be used, and why: setup treats it as absent.
    Damaged(Shown),
}

/// What keeping the record came to.
pub enum Wrote {
    /// There was nothing new to keep, and nothing was written.
    Unchanged,
    /// The record was written; the words say what was done to the state directory, where
    /// anything was.
    Written(Option<Shown>),
}

/// The format of a record, read before the rest of it: a record of a newer format may hold any
/// other fields.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    version: Option<u64>,
}

/// The most of the record that setup reads.
const RECORD_LIMIT: u64 = 64 * 1024;

/// The words a step's work stands in: what [`Record::note`] writes.
const STANDING: [&str; 2] = ["done", "already done"];

/// The count that keeps every temporary name of this process apart.
static TEMPORARIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl Record {
    /// The file the record is kept in, in the state directory.
    pub const FILE: &'static str = "setup.json";

    /// The format that this build writes and reads.
    pub const VERSION: u32 = 1;

    /// Reads the record: bounded, and without following a link at its name. Steps that this build
    /// does not know, and values that are not one of the words of a step whose work stands, are
    /// not carried on.
    #[must_use]
    pub fn read(state_root: &Path) -> Loaded {
        let path = state_root.join(Self::FILE);
        let damaged = |why: Shown| {
            Loaded::Damaged(shown!(
                "the setup record {} could not be used ({}); setup goes on as if there were none",
                Shown::root(&path),
                why
            ))
        };
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Loaded::Absent,
            Err(error) => return damaged(Shown::io(&error)),
            Ok(metadata) if !metadata.is_file() => {
                return damaged(Shown::said("it is not a regular file"));
            }
            Ok(_) => {}
        }
        let bytes = match read_record_file(&path) {
            Ok(bytes) => bytes,
            Err(error) => return damaged(Shown::io(&error)),
        };
        if bytes.len() as u64 > RECORD_LIMIT {
            return Loaded::Large(shown!(
                "the setup record {} is larger than {} bytes, so setup cannot tell which kr wrote it; it does not use or change it",
                Shown::root(&path),
                RECORD_LIMIT
            ));
        }
        let Ok(header) = serde_json::from_slice::<Header>(&bytes) else {
            return damaged(Shown::said("it is not a setup record"));
        };
        match header.version {
            Some(version) if version > u64::from(Self::VERSION) => {
                return Loaded::Newer(u32::try_from(version).unwrap_or(u32::MAX));
            }
            Some(version) if version == u64::from(Self::VERSION) => {}
            _ => return damaged(Shown::said("it has no version that this build knows")),
        }
        let Ok(mut record) = serde_json::from_slice::<Self>(&bytes) else {
            return damaged(Shown::said("it does not have the form of a setup record"));
        };
        record.steps.retain(|step, word| {
            Step::from_id(step).is_some() && STANDING.contains(&word.as_str())
        });
        record.path_files.retain(|file| file.is_absolute());
        Loaded::Found(record)
    }

    /// Writes the record, whole, and replaces the old one in one step: a temporary file with a
    /// name of its own, made exclusively and owner only, is written and synced, then renamed over
    /// the record, and the directory is synced. A state directory that is a link, that belongs to
    /// another user or that is not a directory is refused. A directory that others can use is
    /// tightened, and the words that say so come back.
    ///
    /// # Errors
    ///
    /// Says that the record could not be written, with its path and the cause.
    pub fn write(&self, state_root: &Path) -> Result<Option<Shown>, Shown> {
        let target = state_root.join(Self::FILE);
        let failed = |why: Shown| {
            shown!(
                "the setup record {} could not be written: {}",
                Shown::root(&target),
                why
            )
        };
        let bytes = serde_json::to_vec(self)
            .map_err(|_| failed(Shown::said("the record could not be made")))?;
        let note = prepare_directory(state_root)?;
        let temporary =
            write_temporary(state_root, &bytes).map_err(|error| failed(Shown::io(&error)))?;
        let moved = std::fs::rename(&temporary, &target).and_then(|()| sync_directory(state_root));
        if let Err(error) = moved {
            // This process made the temporary file just now, under its own name.
            let _ = std::fs::remove_file(&temporary);
            return Err(failed(Shown::io(&error)));
        }
        Ok(note)
    }

    /// Keeps the record where this run changed something that it records and the record holds
    /// something that the one this run read, `read`, did not. A run in which no step changed
    /// anything, or one that has nothing new to keep, writes nothing, not even the directory:
    /// `acted` says whether a step changed something (see [`acted`]). A record that a newer `kr`
    /// wrote, or that is too large to read, is never replaced.
    ///
    /// # Errors
    ///
    /// Says that the record could not be written, as [`Self::write`] does.
    pub fn keep(&self, read: &Loaded, state_root: &Path, acted: bool) -> Result<Wrote, Shown> {
        let none = Self::default();
        let baseline = match read {
            Loaded::Newer(_) | Loaded::Large(_) => return Ok(Wrote::Unchanged),
            Loaded::Found(record) => record,
            Loaded::Absent | Loaded::Damaged(_) => &none,
        };
        if !acted || self == baseline {
            Ok(Wrote::Unchanged)
        } else {
            self.write(state_root).map(Wrote::Written)
        }
    }

    /// The record that a run starts from, given what reading found: the one read, or none.
    #[must_use]
    pub fn start_from(read: &Loaded) -> Self {
        match read {
            Loaded::Found(record) => record.clone(),
            _ => Self::default(),
        }
    }

    /// Whether the record says the step's work stands.
    #[must_use]
    pub fn holds(&self, step: Step) -> bool {
        self.steps
            .get(step.id())
            .is_some_and(|word| STANDING.contains(&word.as_str()))
    }

    /// Notes what a step came to: a step whose work stands is recorded, and so is a step that
    /// changed something and did not finish (it stands as `done`: the part that it made is there).
    /// One that came to anything else keeps the record it had. The check changes nothing, so it
    /// leaves nothing to keep.
    pub fn note(&mut self, step: Step, outcome: &Outcome) {
        if step == Step::Check {
            return;
        }
        let word = if outcome.holds() {
            outcome.word()
        } else if outcome.changed() {
            STANDING[0]
        } else {
            return;
        };
        self.version = Self::VERSION;
        self.steps.insert(step.id().to_owned(), word.to_owned());
    }
}

kr_client::debug_as_name!(Record);

/// Reads the record file, without following a link at its name and without blocking on a file
/// that is not a regular one.
fn read_record_file(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("it is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Makes the state directory ready for the record: a directory that is not there is made owner
/// only; a link, another user's directory and a file that is not a directory are refused; a
/// directory that group or others can use is tightened to owner only, and the words say so.
fn prepare_directory(state_root: &Path) -> Result<Option<Shown>, Shown> {
    let refuse = |why: Shown| {
        shown!(
            "the setup record could not be written: the state directory {} {}",
            Shown::root(state_root),
            why
        )
    };
    // The path's own last name is judged: a name that ends in a separator would lead through a link
    // to its target, and hide the link.
    let own_name: PathBuf = state_root.components().collect();
    let metadata = match std::fs::symlink_metadata(&own_name) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            kr_ipc::paths::create_dir_all_owner_only(state_root).map_err(|error| {
                shown!(
                    "the setup record could not be written: {} could not be made: {}",
                    Shown::root(state_root),
                    Shown::io(&error)
                )
            })?;
            return Ok(None);
        }
        Err(error) => return Err(refuse(shown!("cannot be read: {}", Shown::io(&error)))),
        Ok(metadata) => metadata,
    };
    if metadata.file_type().is_symlink() {
        return Err(refuse(Shown::said("is a link, so setup does not use it")));
    }
    if !metadata.is_dir() {
        return Err(refuse(Shown::said("is not a directory")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        if metadata.uid() != rustix::process::geteuid().as_raw() {
            return Err(refuse(Shown::said("belongs to another user")));
        }
        if metadata.mode() & 0o077 != 0 {
            std::fs::set_permissions(state_root, std::fs::Permissions::from_mode(0o700)).map_err(
                |error| {
                    refuse(shown!(
                        "could not be made owner only: {}",
                        Shown::io(&error)
                    ))
                },
            )?;
            return Ok(Some(shown!(
                "the state directory {} could be used by others; setup made it owner only",
                Shown::root(state_root)
            )));
        }
    }
    Ok(None)
}

/// Writes `bytes` to a file in `directory` whose name is made for this call, exclusively and with
/// owner-only access, and syncs it. The name comes back.
fn write_temporary(directory: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::sync::atomic::Ordering;
    for _ in 0..16 {
        let name = format!(
            ".setup.json.{}.{}.partial",
            std::process::id(),
            TEMPORARIES.fetch_add(1, Ordering::Relaxed)
        );
        let path = directory.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                let written = file.write_all(bytes).and_then(|()| file.sync_all());
                if let Err(error) = written {
                    // The file this call made just now.
                    let _ = std::fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("no free name for the temporary file"))
}

/// Syncs the directory, so that the rename is kept. A system that cannot sync a directory is
/// left as it is.
fn sync_directory(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(directory)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{TEMPORARIES, write_temporary};

    #[test]
    fn a_link_at_the_next_temporary_name_is_not_followed() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let state = dir.path().join("state");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&state).expect("a state folder");
        std::fs::create_dir_all(&outside).expect("an outside folder");
        let victim = outside.join("victim");
        std::fs::write(&victim, "keep me").expect("a file outside");
        // Links at the names that the code tries next: this process's number and the counter.
        let next = TEMPORARIES.load(Ordering::Relaxed);
        for offset in 0..4 {
            let name = format!(
                ".setup.json.{}.{}.partial",
                std::process::id(),
                next + offset
            );
            std::os::unix::fs::symlink(&victim, state.join(name)).expect("a link");
        }
        let made = write_temporary(&state, b"new record");
        assert_eq!(
            std::fs::read(&victim).expect("the file outside"),
            b"keep me",
            "nothing is written through a link"
        );
        let made = made.expect("a temporary file under a free name");
        assert_eq!(
            std::fs::read(&made).expect("the temporary file"),
            b"new record"
        );
        assert!(
            std::fs::symlink_metadata(&made)
                .expect("metadata")
                .file_type()
                .is_file()
        );
    }
}
