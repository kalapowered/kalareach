//! `kr setup`: what each step does, and what it never does.
//!
//! Every case works in a temporary home folder of its own and runs the steps against a stand-in for
//! the terminal and for this program's own commands. The stand-in records each line said, each
//! question asked and each command called, and starts nothing; no case writes a file outside its
//! own folder.

#![cfg(unix)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::Parser as _;
use kr_cli::cli::{Cli, SetupArguments};
use kr_cli::error::CliError;
use kr_cli::output::{self, Document};
use kr_cli::report::Completion;
use kr_cli::setup::OPENING_PROMPT;
use kr_cli::setup::course::{Course, Go};
use kr_cli::setup::path::{self, Added, Choice, Profile, Syntax};
use kr_cli::setup::plan::{
    Loaded, Outcome, Plan, Record, Step, Wrote, acted, definition_unreported,
    next_commands as listed,
};
use kr_cli::setup::start::{Machine, battery_from, battery_in, desktop_named};
use kr_cli::setup::steps::{Agent, Call, Environment, Host, Ran, Surface};
use kr_cli::setup::{first_run, run_course, run_steps};
use kr_cli::skill;
use kr_client::shown::Shown;
use kr_controller::agent_tools::Installer;
use kr_ipc::paths::HostPaths;
use kr_shell_integration::host::startup::HomeLayout;
use kr_shell_integration::host::terminal_profile::ProfileTerminal;

/// What the stand-in saw, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Said(String),
    Ran(Call),
    Asked(String),
    Attached(Call),
}

/// The terminal and this program's own commands, recorded. The stand-in keeps a small world of
/// what the commands have done, so that a status command answers what an earlier install did.
struct Stand {
    events: RefCell<Vec<Event>>,
    world: RefCell<BTreeSet<String>>,
    failing: BTreeSet<&'static str>,
    exit: Option<i32>,
    /// The lines the person types after a prompt shows, one to each time it is asked. Where none is
    /// left, the input has ended.
    typed: RefCell<VecDeque<String>>,
    /// The lines that stand in the terminal's queue before the prompt shows: typed while an
    /// installer ran. A prompt throws them away, and nothing reads them.
    queued: RefCell<Vec<String>>,
    /// How many queued lines the prompts threw away.
    discarded: Cell<usize>,
    /// The status commands, by the command that does their step again, that end with a failure, and
    /// what each writes on its errors.
    unreadable: BTreeMap<&'static str, &'static str>,
    /// The status commands, by the same name, that end with success and say this document.
    replies: BTreeMap<&'static str, &'static str>,
    /// What the command that turns lingering on printed and how it ended, where a case gives it.
    enable: Option<Ran>,
    /// What a command that fails writes on its output and on its errors, by the command that does
    /// its step again.
    printed_on_failure: BTreeMap<&'static str, (String, &'static str)>,
    /// What `kr account show --json` answers, one answer to each read and the last one for every
    /// read after it. Where a case gives none, the stand-in answers from its world: signed out
    /// until a sign-in has run.
    account: Vec<Ran>,
    /// How many times `kr account show --json` was read.
    account_reads: Cell<usize>,
    /// How much time the run has waited, on the stand-in's own clock: nothing really sleeps.
    waited: Cell<Duration>,
    /// Where the stand-in's clock started.
    started: Instant,
    /// Whether the sign-in command could open a browser page: its document says so.
    browser: bool,
    /// How long each read that has a bound of its own takes on the stand-in's clock, up to that
    /// bound: a read that is slow, as a daemon that does not answer is.
    read_takes: Option<Duration>,
    /// Each read that had a bound of its own: the bound, and the stand-in's clock when it began.
    bounded_reads: RefCell<Vec<(Duration, Duration)>>,
    /// The state folder whose setup record is read when the sign-in command starts.
    watched: Option<PathBuf>,
    /// What the setup record held when the sign-in command started: nothing where the stand-in did
    /// not see a sign-in start, and `Some(None)` where no record stood.
    record_at_sign_in: RefCell<Option<Option<String>>>,
    /// Where a case exercises the real skill writer, both status and install use this tree.
    installer: Option<Installer>,
    /// What the sign-in command prints where it ends with success, in place of its document.
    sign_in_prints: Option<&'static str>,
    /// What the identity's file says now: a file read that the stand-in answers at once.
    identity: RefCell<Environment>,
    /// What the identity's file says from the moment the person sends the Enter of the opening:
    /// another terminal changed it while the prompt waited.
    identity_after_enter: RefCell<Option<Environment>>,
    /// How many times a step read the identity's file.
    identity_reads: Cell<usize>,
    /// Whether the read of lingering fails from its second read on: the system answers once, and
    /// then does not.
    linger_unread_after_the_first: bool,
    /// How many times lingering was read.
    linger_reads: Cell<usize>,
    /// The status commands, by the same name, that answer one document to each read: `None` is a
    /// read that fails. A read after the last answer fails and is noted in `past_the_answers`,
    /// unless the command is in `repeating`, which answers its last document again.
    in_turn: RefCell<BTreeMap<&'static str, VecDeque<Option<&'static str>>>>,
    /// The commands of `in_turn` that answer their last document for every read after it.
    repeating: BTreeSet<&'static str>,
    /// The commands of `in_turn` that were read after their last answer, one entry for each read.
    past_the_answers: RefCell<Vec<&'static str>>,
}

/// What `kr account show --json` writes where the sign-in stands as `name` says. Each document is a
/// fixture text, and a case inside the crate holds that the command's own function writes exactly
/// that text for the state.
fn account_document(name: &str) -> Ran {
    let text = match name {
        "signed_out" => include_str!("fixtures/account_show/signed_out.json"),
        "waiting_for_browser" => include_str!("fixtures/account_show/waiting_for_browser.json"),
        "finishing" => include_str!("fixtures/account_show/finishing.json"),
        "ended" => include_str!("fixtures/account_show/ended.json"),
        "signed_in" => include_str!("fixtures/account_show/signed_in.json"),
        "signed_in_without_the_right" => {
            include_str!("fixtures/account_show/signed_in_without_the_right.json")
        }
        "signed_in_withheld" => include_str!("fixtures/account_show/signed_in_withheld.json"),
        "unavailable" => include_str!("fixtures/account_show/unavailable.json"),
        other => panic!("no fixture document for {other}"),
    };
    Ran {
        ok: true,
        output: text.as_bytes().to_vec(),
        ..Ran::default()
    }
}

/// How many times the stand-in is asked before it counts the run as one that asks without an end.
const ASKS_WITHOUT_END: usize = 100;

/// How long a run waits, and how often it reads where the sign-in stands, before the stand-in says
/// that the sign-in ended: six times the ten minutes of the wait, and far more reads than any run.
const WAIT_WITHOUT_END: Duration = Duration::from_secs(3600);
const READS_WITHOUT_END: usize = 1000;

/// The address that the stand-in's sign-in command gives.
const SIGN_IN_ADDRESS: &str = "https://account.example/sign-in?code=1";

/// The summary a command prints when it runs without JSON.
fn summary_of(call: &Call) -> String {
    format!("{} finished; nothing more to do.\n", call.retry())
}

impl Stand {
    fn new() -> Self {
        Self {
            events: RefCell::new(Vec::new()),
            world: RefCell::new(BTreeSet::new()),
            failing: BTreeSet::new(),
            exit: None,
            typed: RefCell::new(VecDeque::from([String::new()])),
            queued: RefCell::new(Vec::new()),
            discarded: Cell::new(0),
            unreadable: BTreeMap::new(),
            replies: BTreeMap::new(),
            enable: None,
            printed_on_failure: BTreeMap::new(),
            account: Vec::new(),
            account_reads: Cell::new(0),
            waited: Cell::new(Duration::ZERO),
            started: Instant::now(),
            browser: true,
            read_takes: None,
            bounded_reads: RefCell::new(Vec::new()),
            watched: None,
            record_at_sign_in: RefCell::new(None),
            installer: None,
            sign_in_prints: None,
            identity: RefCell::new(Environment::Recorded),
            identity_after_enter: RefCell::new(None),
            identity_reads: Cell::new(0),
            linger_unread_after_the_first: false,
            linger_reads: Cell::new(0),
            in_turn: RefCell::new(BTreeMap::new()),
            repeating: BTreeSet::new(),
            past_the_answers: RefCell::new(Vec::new()),
        }
    }

    /// A stand-in whose status command for `retry` answers these, one to each read. A read after
    /// the last answer fails, and the case that holds the stand-in asserts `past_the_answers` is
    /// empty.
    fn answering_in_turn(self, retry: &'static str, answers: &[Option<&'static str>]) -> Self {
        self.in_turn
            .borrow_mut()
            .insert(retry, answers.iter().copied().collect());
        self
    }

    /// Like `answering_in_turn`, and the last answer is given again for every read after it.
    fn answering_then_repeating(
        mut self,
        retry: &'static str,
        answers: &[Option<&'static str>],
    ) -> Self {
        self.repeating.insert(retry);
        self.answering_in_turn(retry, answers)
    }

    /// The status commands that were read after their last answer.
    fn past_the_answers(&self) -> Vec<&'static str> {
        self.past_the_answers.borrow().clone()
    }

    /// A stand-in whose read of lingering fails from the second read on.
    fn with_lingering_unread_after_its_first_read(mut self) -> Self {
        self.linger_unread_after_the_first = true;
        self
    }

    /// A stand-in whose identity's file says `environment` from the start.
    fn with_identity(self, environment: Environment) -> Self {
        *self.identity.borrow_mut() = environment;
        self
    }

    /// A stand-in whose identity's file changes to `environment` when the person sends the Enter of
    /// the opening.
    fn with_identity_changing_at_the_enter(self, environment: Environment) -> Self {
        *self.identity_after_enter.borrow_mut() = Some(environment);
        self
    }

    /// How many times a step read the identity's file.
    fn identity_reads(&self) -> usize {
        self.identity_reads.get()
    }

    /// A stand-in whose sign-in command ends with success and prints `text`, which is not its
    /// document.
    fn printing_on_sign_in(mut self, text: &'static str) -> Self {
        self.sign_in_prints = Some(text);
        self
    }

    /// A stand-in that reads the setup record in `state` at the moment the sign-in command starts.
    fn watching_the_record_in(mut self, state: PathBuf) -> Self {
        self.watched = Some(state);
        self
    }

    /// What the setup record held when the sign-in command started, where it started.
    fn record_at_sign_in(&self) -> Option<Option<String>> {
        self.record_at_sign_in.borrow().clone()
    }

    /// A stand-in whose reads that have a bound of their own take this long, up to the bound.
    fn with_slow_reads(mut self, takes: Duration) -> Self {
        self.read_takes = Some(takes);
        self
    }

    /// Each read that had a bound of its own: the bound, and the clock when it began.
    fn bounded_reads(&self) -> Vec<(Duration, Duration)> {
        self.bounded_reads.borrow().clone()
    }

    /// A stand-in whose sign-in command could open no browser page.
    fn without_a_browser(mut self) -> Self {
        self.browser = false;
        self
    }

    /// A stand-in whose `kr account show --json` answers these, one to each read.
    fn account_says(mut self, answers: Vec<Ran>) -> Self {
        self.account = answers;
        self
    }

    /// How many times `kr account show --json` was read.
    fn account_reads(&self) -> usize {
        self.account_reads.get()
    }

    /// A stand-in whose person types these lines, one to each time a prompt asks.
    fn typing(self, lines: &[&str]) -> Self {
        *self.typed.borrow_mut() = lines.iter().map(|line| (*line).to_owned()).collect();
        self
    }

    /// A stand-in whose terminal holds these lines in its queue before the first prompt shows.
    fn with_queued(self, lines: &[&str]) -> Self {
        *self.queued.borrow_mut() = lines.iter().map(|line| (*line).to_owned()).collect();
        self
    }

    /// How much time the run waited, on the stand-in's clock.
    fn waited(&self) -> Duration {
        self.waited.get()
    }

    /// How many queued lines the prompts threw away.
    fn discarded(&self) -> usize {
        self.discarded.get()
    }

    /// The lines still in the terminal's queue.
    fn still_queued(&self) -> usize {
        self.queued.borrow().len()
    }

    /// Whether a sign-in was started: the sign-in command ran.
    fn sign_in_started(&self) -> bool {
        self.calls().contains(&Call::AccountSignIn)
    }

    /// A stand-in whose status command for `retry` ends with success and says `document`.
    fn replying(mut self, retry: &'static str, document: &'static str) -> Self {
        self.replies.insert(retry, document);
        self
    }

    /// A stand-in whose status command for `retry` fails.
    fn unreadable(self, retry: &'static str) -> Self {
        self.unreadable_saying(retry, "")
    }

    /// A stand-in whose status command for `retry` fails and writes `errors` on its errors.
    fn unreadable_saying(mut self, retry: &'static str, errors: &'static str) -> Self {
        self.unreadable.insert(retry, errors);
        self
    }

    /// A stand-in whose input ends where setup waits for Enter.
    fn at_the_end_of_input(self) -> Self {
        self.typed.borrow_mut().clear();
        self
    }

    /// Answers the call that turns lingering on with what a run of the command came to.
    fn enabling(mut self, ran: Ran) -> Self {
        self.enable = Some(ran);
        self
    }

    fn failing(mut self, retry: &'static str) -> Self {
        self.failing.insert(retry);
        self
    }

    /// A stand-in whose command for `retry` fails, writing `output` on its output and `errors` on
    /// its errors.
    fn failing_with(
        mut self,
        retry: &'static str,
        output: impl Into<String>,
        errors: &'static str,
    ) -> Self {
        self.failing.insert(retry);
        self.printed_on_failure
            .insert(retry, (output.into(), errors));
        self
    }

    /// A stand-in whose attached command exits with `code`.
    fn exiting(mut self, code: i32) -> Self {
        self.exit = Some(code);
        self
    }

    /// Starts with `fact` already true in the stand-in's small world: `daemon` (a daemon answers),
    /// `login`, `boot` (the boot start is chosen), `linger` (lingering is on), `power` (a power
    /// setting is chosen) or `keys-<word>` (the host's record of where it keeps its keys).
    fn holding(self, fact: &str) -> Self {
        self.world.borrow_mut().insert(fact.to_owned());
        self
    }

    /// A stand-in whose world already holds what these commands make.
    fn already(self, keys: &[&str]) -> Self {
        for key in keys {
            self.world.borrow_mut().insert((*key).to_owned());
        }
        self
    }

    /// The commands that were run attached to the terminal, in order.
    fn attached(&self) -> Vec<Call> {
        self.events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Event::Attached(call) => Some(call.clone()),
                _ => None,
            })
            .collect()
    }

    /// How many times a prompt asked the person for a line.
    fn asks(&self) -> usize {
        self.events
            .borrow()
            .iter()
            .filter(|event| matches!(event, Event::Asked(_)))
            .count()
    }

    fn calls(&self) -> Vec<Call> {
        self.events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Event::Ran(call) => Some(call.clone()),
                _ => None,
            })
            .collect()
    }

    /// The calls that change something, in order.
    fn actions(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|call| {
                !matches!(
                    call,
                    Call::ShellStatus
                        | Call::StartupShow
                        | Call::SkillStatus(_)
                        | Call::PowerShow
                        | Call::LoginItemStatus
                        | Call::LingerStatus
                        | Call::TerminalProfileStatus
                        | Call::AccountShow
                        | Call::NetworkShow
                        | Call::DeviceList
                )
            })
            .collect()
    }

    /// The calls that only read, in order.
    fn reads(&self) -> Vec<Call> {
        let changes = self.actions();
        self.calls()
            .into_iter()
            .filter(|call| !changes.contains(call))
            .collect()
    }

    fn said(&self) -> Vec<String> {
        self.events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Event::Said(line) => Some(line.clone()),
                _ => None,
            })
            .collect()
    }

    fn answer(&self, document: String) -> Ran {
        Ran {
            ok: true,
            output: document.into_bytes(),
            ..Ran::default()
        }
    }
}

impl Surface for Stand {
    fn say(&self, line: &Shown) {
        self.events.borrow_mut().push(Event::Said(line.to_string()));
    }

    fn invoke_within(&self, call: &Call, within: Duration) -> Ran {
        self.bounded_reads
            .borrow_mut()
            .push((within, self.waited.get()));
        if let Some(takes) = self.read_takes {
            // The read ends at its own bound at the latest, as the real command is ended there.
            self.waited.set(self.waited.get() + takes.min(within));
        }
        self.invoke(call)
    }

    fn invoke(&self, call: &Call) -> Ran {
        self.events.borrow_mut().push(Event::Ran(call.clone()));
        if let Some(installer) = &self.installer
            && let Call::SkillStatus(agent) | Call::SkillInstall(agent) = call
        {
            let params = skill::parse(agent.id(), "user", None).expect("user scope");
            let document = if matches!(call, Call::SkillStatus(_)) {
                let status = installer.status(&params).expect("status");
                Document::new()
                    .with("ok", skill::is_intact(&status))
                    .with("status", skill::reported(&status))
            } else {
                let install = installer.install(&params).expect("install");
                Document::new()
                    .with("ok", true)
                    .with("install", skill::installed(&install))
            };
            // The structured result exposes the same document that the CLI sends to stdout.
            let value = output::tool_result(document)
                .structured_content
                .expect("a document");
            return self.answer(value.to_string());
        }
        let status = matches!(
            call,
            Call::ShellStatus
                | Call::StartupShow
                | Call::SkillStatus(_)
                | Call::AccountShow
                | Call::NetworkShow
                | Call::DeviceList
                | Call::LoginItemStatus
                | Call::PowerShow
                | Call::LingerStatus
                | Call::TerminalProfileStatus
        );
        if *call == Call::LingerStatus && self.linger_unread_after_the_first {
            let read = self.linger_reads.get();
            self.linger_reads.set(read + 1);
            if read >= 1 {
                return Ran {
                    errors: b"the system did not answer".to_vec(),
                    ..Ran::default()
                };
            }
        }
        if status && let Some(answers) = self.in_turn.borrow_mut().get_mut(call.retry()) {
            let next = if answers.len() == 1 && self.repeating.contains(call.retry()) {
                answers.front().copied()
            } else {
                answers.pop_front()
            };
            let Some(next) = next else {
                self.past_the_answers.borrow_mut().push(call.retry());
                return Ran {
                    errors: b"the system did not answer".to_vec(),
                    ..Ran::default()
                };
            };
            return match next {
                Some(document) => self.answer(document.to_owned()),
                None => Ran {
                    errors: b"the system did not answer".to_vec(),
                    ..Ran::default()
                },
            };
        }
        if status && let Some(errors) = self.unreadable.get(call.retry()) {
            return Ran {
                errors: errors.as_bytes().to_vec(),
                ..Ran::default()
            };
        }
        if status && let Some(document) = self.replies.get(call.retry()) {
            return self.answer((*document).to_owned());
        }
        let done = |key: &str| self.world.borrow().contains(key);
        let make = |key: String| {
            if self.failing.contains(call.retry()) {
                Ran::default()
            } else {
                self.world.borrow_mut().insert(key);
                Ran {
                    ok: true,
                    ..Ran::default()
                }
            }
        };
        match call {
            // The shape of the document `kr shell status --json` writes: the state of each file is
            // in `entries`, and `flags` lists the package's own flags as words.
            Call::ShellStatus => self.answer(format!(
                r#"{{"shells":[{{"shell":"zsh","executable":null,"flags":["--login"],"version":null,"editor_abi":null,"integration_version":null,"integration_mode":"managed","entries":[{{"path":"/home/someone/.zshrc","reason":"the interactive file this shell reads","installed":{},"change":null}}]}}]}}"#,
                done("shell")
            )),
            Call::ShellInstall => make("shell".to_owned()),
            // The shape of the document `kr host startup --json` writes: the start that is chosen,
            // what the host's configuration document turned out to be, and the boot start's record.
            Call::StartupShow => {
                let (controller, source, document_state, revision) = if done("startup") {
                    (r#""standalone""#, "host_configuration", "loaded", "1")
                } else {
                    ("null", "default", "absent", "0")
                };
                let boot_start = ["directory", "keyring", "not_chosen", "unreadable"]
                    .into_iter()
                    .find(|word| done(&format!("keys-{word}")))
                    .map_or(String::new(), |word| {
                        // `no-manager`: no user service manager answers on this host.
                        let manager = if done("no-manager") {
                            r#","manager":false"#
                        } else {
                            ""
                        };
                        format!(r#","boot_start":{{"keys":"{word}"{manager}}}"#)
                    });
                let definition = if done("boot") {
                    r#","definition":{"state":"matches","boot":true,"boot_enabled":true}"#
                } else if done("boot-unenabled") {
                    // The record has the choice and the manager does not say the unit is enabled.
                    r#","definition":{"state":"matches","boot":true,"boot_enabled":false}"#
                } else {
                    ""
                };
                self.answer(format!(
                    r#"{{"ok":true,"environment_id":"x","startup":{{"controller":{controller},"source":"{source}","document":"/x","document_state":"{document_state}","revision":"{revision}"{boot_start}{definition}}}}}"#
                ))
            }
            Call::StartupStandalone => make("startup".to_owned()),
            Call::NetworkJoin => make("network".to_owned()),
            // The configuration that a joined host holds: the account service is its relay.
            Call::NetworkShow => self.answer(
                include_str!("fixtures/network_show/account_relay.json").to_owned(),
            ),
            // The shape of `kr skill status --json`: `drift` lists what no longer matches the
            // record, and a fact `drift-<agent>` gives an agent one gap. `ok` is what the command
            // says: the installation is whole (installed, nothing drifted, every file as it was
            // written), so it is false where the skill is not installed, and a fact
            // `damaged-<agent>` changes a file of an installation with no gap.
            Call::SkillStatus(agent) => {
                let installed = done(agent.id());
                let gap = done(&format!("drift-{}", agent.id()));
                let damaged = done(&format!("damaged-{}", agent.id()));
                let drift = if gap {
                    r#""the hook element for the end of a turn is missing""#
                } else {
                    ""
                };
                let files = if installed {
                    format!(r#"{{"intact":{}}}"#, !damaged)
                } else {
                    String::new()
                };
                self.answer(format!(
                    r#"{{"ok":{},"status":{{"agent":"{}","scope":"user","installed":{installed},"drift":[{drift}],"files":[{files}]}}}}"#,
                    installed && !gap && !damaged, agent.id()
                ))
            }
            Call::SkillInstall(agent) => {
                for change in ["removal", "reinstallation", "unconfirmed"] {
                    if done(&format!("{change}-{}", agent.id())) {
                        return self.answer(format!(r#"{{"ok":false,"unfinished":"{}","change":"{change}"}}"#, agent.id()));
                    }
                }
                if done(&format!("removed-{}", agent.id())) {
                    return self.answer(format!(r#"{{"ok":true,"left_off":"{}"}}"#, agent.id()));
                }
                let made = make(agent.id().to_owned());
                let next = if *agent == Agent::Codex {
                    r#""trust the hooks""#
                } else {
                    ""
                };
                Ran {
                    output: format!(r#"{{"ok":true,"install":{{"agent":"{}","scope":"user","finished":true,"unresolved":[],"next_steps":[{next}]}}}}"#, agent.id()).into_bytes(),
                    ..made
                }
            }
            Call::Pair => make("pair".to_owned()),
            // The paired devices: one that is not revoked where the world holds `paired`.
            Call::DeviceList => self.answer(
                if done("paired") {
                    r#"{"ok":true,"devices":[{"revoked":true,"grant_expired":false},{"revoked":false,"grant_expired":false}]}"#
                } else {
                    r#"{"ok":true,"devices":[{"revoked":true,"grant_expired":false}]}"#
                }
                .to_owned(),
            ),
            // One answer to each read: the case's own, or the world's (a sign-in has run or not).
            Call::AccountShow => {
                let read = self.account_reads.get();
                self.account_reads.set(read + 1);
                // A run that has waited for longer than any wait it has, or has read more often
                // than any run does, is told that the sign-in ended: a wait that never ends
                // then ends in the case's own assertions, not in this helper.
                if self.waited.get() > WAIT_WITHOUT_END || read >= READS_WITHOUT_END {
                    account_document("ended")
                } else {
                    match self.account.get(read).or_else(|| self.account.last()) {
                        Some(answer) => answer.clone(),
                        None if done("signed-in") => account_document("signed_in"),
                        None => account_document("signed_out"),
                    }
                }
            }
            Call::AccountSignIn => make("signed-in".to_owned()),
            Call::Restart => make("daemon".to_owned()),
            Call::PowerShow => {
                if done("daemon") {
                    let setting = if done("power-battery") {
                        "battery_too"
                    } else if done("power") {
                        "mains_only"
                    } else {
                        "off"
                    };
                    // The configuration declares a value where the person chose one, `off` too;
                    // the setting reads `off` for the default and for a chosen `off` alike. The
                    // member is `null` where the configuration cannot be read.
                    let declared = if done("power-unread") {
                        "null".to_owned()
                    } else {
                        ["power", "power-battery", "power-off"]
                            .iter()
                            .any(|fact| done(fact))
                            .to_string()
                    };
                    self.answer(format!(
                        r#"{{"ok":true,"setting_declared":{declared},"power":{{"setting":"{setting}"}}}}"#
                    ))
                } else {
                    Ran::default()
                }
            }
            Call::PowerMains => make("power".to_owned()),
            Call::LoginItemStatus => self.answer(format!(
                r#"{{"state":"{}"}}"#,
                if done("login") { "installed" } else { "none" }
            )),
            Call::LoginItemInstall => make("login".to_owned()),
            Call::StartupBoot => make("boot".to_owned()),
            Call::LingerStatus => self.answer(
                if done("linger") {
                    r#"{"ok":true,"linger":"on","recorded":true}"#
                } else {
                    r#"{"ok":true,"linger":"off","recorded":false}"#
                }
                .to_owned(),
            ),
            Call::LingerEnable => match &self.enable {
                Some(ran) => {
                    if ran.ok {
                        self.world.borrow_mut().insert("linger".to_owned());
                    }
                    ran.clone()
                }
                None => {
                    // A command that fails prints no document here; one that goes well prints
                    // the document of the end that it reached.
                    let made = make("linger".to_owned());
                    if made.ok {
                        Ran {
                            output: br#"{"ok":true,"linger":"on","changed":true,"end":"turned_on_and_recorded"}"#
                                .to_vec(),
                            ..made
                        }
                    } else {
                        made
                    }
                }
            },
            // The shape of `kr host terminal-profile status --json`: the programs of the platform,
            // each with the state of its profile, and what a window needs. The facts:
            // `terminal-present` (the program is found), `terminal-profile` (its profile is
            // written), `terminal-default` (the profile is its default), `terminal-made` (the
            // record holds a default that this installation made), `terminal-pending` (a change
            // waits for the program to quit). The start and the shell entry follow the facts of
            // the steps that make them.
            Call::TerminalProfileStatus => {
                let profile = if done("terminal-default") {
                    "default"
                } else if done("terminal-profile") {
                    "matches"
                } else {
                    "none"
                };
                let pending = if done("terminal-pending") {
                    r#","pending":"install""#
                } else {
                    ""
                };
                let made = if done("terminal-made") {
                    r#","default_made":true"#
                } else {
                    ""
                };
                // What starts the host with no command typed: the login item or the boot start.
                // The choice of a start (`startup`, even a `service` one) is not this, which is
                // what a host that has chosen and has neither shows.
                let start = if done("login") {
                    r#""login_item""#
                } else if done("boot") {
                    r#""boot""#
                } else {
                    "null"
                };
                let entry = if done("shell") {
                    r#""installed""#
                } else {
                    r#""not_installed""#
                };
                // A second program whose profile is the default (`terminal-second-default`).
                let second = if done("terminal-second-default") {
                    r#",{"terminal":"gnome-terminal","name":"GNOME Terminal","installed":true,"profile":"default"}"#
                } else {
                    ""
                };
                self.answer(format!(
                    r#"{{"ok":true,"terminals":[{{"terminal":"konsole","name":"Konsole","installed":{},"profile":"{profile}"{pending}{made}}}{second}],"no_profile_to_add_to":[],"readiness":{{"shell":"zsh","shell_entry":{entry},"sign_in_start":{start}}}}}"#,
                    done("terminal-present")
                ))
            }
            // The document `kr host terminal-profile install --json` writes: whether the default
            // was made, whether it waits for the program (`terminal-running`), and the gate that
            // held it back (`terminal-gate`).
            Call::TerminalProfileInstall(_) => {
                if self.failing.contains(call.retry()) {
                    Ran::default()
                } else {
                    let (default, pending, no_default) = if done("terminal-running") {
                        self.world
                            .borrow_mut()
                            .insert("terminal-pending".to_owned());
                        (false, true, "null")
                    } else if done("terminal-gate") {
                        (false, false, r#""trial_failed""#)
                    } else {
                        let mut world = self.world.borrow_mut();
                        world.insert("terminal-default".to_owned());
                        world.insert("terminal-made".to_owned());
                        (true, false, "null")
                    };
                    self.world
                        .borrow_mut()
                        .insert("terminal-profile".to_owned());
                    self.answer(format!(
                        r#"{{"ok":true,"terminal":"konsole","default":{default},"pending":{pending},"no_default":{no_default}}}"#
                    ))
                }
            }
        }
    }

    fn act(&self, call: &Call) -> Ran {
        if *call == Call::AccountSignIn
            && let Some(state) = &self.watched
        {
            *self.record_at_sign_in.borrow_mut() =
                Some(fs::read_to_string(state.join("setup.json")).ok());
        }
        let ran = self.invoke(call);
        // A command that fails writes what a case says it wrote, on each stream.
        if !ran.ok
            && let Some((output, errors)) = self.printed_on_failure.get(call.retry())
        {
            return Ran {
                output: output.as_bytes().to_vec(),
                errors: errors.as_bytes().to_vec(),
                ..ran
            };
        }
        // A command that writes a document gives it back even under --yes.
        let output = if *call == Call::AccountSignIn && ran.ok {
            match self.sign_in_prints {
                Some(text) => text.as_bytes().to_vec(),
                None => format!(
                    r#"{{"ok":true,"opened":{},"authorise_url":"{SIGN_IN_ADDRESS}","redirect_address":"127.0.0.1:8765","expires_at_ms":1}}"#,
                    self.browser
                )
                .into_bytes(),
            }
        } else if matches!(
            call,
            Call::LingerEnable | Call::SkillInstall(_) | Call::TerminalProfileInstall(_)
        ) {
            ran.output.clone()
        } else {
            summary_of(call).into_bytes()
        };
        Ran { output, ..ran }
    }

    fn show(&self, printed: &[u8]) {
        let mut events = self.events.borrow_mut();
        for line in String::from_utf8_lossy(printed).lines() {
            events.push(Event::Said(line.to_owned()));
        }
    }

    fn ask(&self, prompt: &Shown) -> Option<String> {
        // What stood in the terminal's queue is thrown away before the prompt, and never read.
        let thrown = std::mem::take(&mut *self.queued.borrow_mut()).len();
        self.discarded.set(self.discarded.get() + thrown);
        let mut events = self.events.borrow_mut();
        // A run that shows its prompt again and again, with no input left, is given an Enter at a
        // count that no run reaches: the run goes on, and the case's own assertions on how often
        // it asked fail, so that a prompt that never ends cannot hold the case.
        let asked = events
            .iter()
            .filter(|event| matches!(event, Event::Asked(_)))
            .count();
        events.push(Event::Asked(prompt.to_string()));
        drop(events);
        if asked >= ASKS_WITHOUT_END {
            return Some(String::new());
        }
        let line = self.typed.borrow_mut().pop_front();
        if line.as_deref() == Some("")
            && let Some(changed) = self.identity_after_enter.borrow_mut().take()
        {
            *self.identity.borrow_mut() = changed;
        }
        line
    }

    fn identity(&self) -> Environment {
        self.identity_reads.set(self.identity_reads.get() + 1);
        self.identity.borrow().clone()
    }

    fn now(&self) -> Instant {
        self.started + self.waited.get()
    }

    fn wait(&self, time: Duration) {
        // The stand-in's clock moves and nothing sleeps.
        self.waited.set(self.waited.get() + time);
    }

    fn attach(&self, call: &Call, _go: Go) -> Option<i32> {
        self.events.borrow_mut().push(Event::Attached(call.clone()));
        let code = self
            .exit
            .unwrap_or_else(|| i32::from(self.failing.contains(call.retry())));
        Some(code)
    }
}

/// The commands of `calls` as a person types them, for a case's message: a call's own debug form
/// hides its arguments.
fn typed(calls: &[Call]) -> Vec<String> {
    calls
        .iter()
        .map(|call| format!("kr {}", call.arguments().join(" ")))
        .collect()
}

/// Runs the steps of `plan` as a run does after its opening, with the notice of the daily read not
/// shown yet, and with nothing that keeps the record before the sign-in. The course of the run is
/// read first, as a run reads it; the stand-in forgets what that read saw, so that a case that counts
/// the commands of the steps counts only what the steps ran. The cases of the course itself go
/// through [`run_steps`].
fn execute(host: &Host, plan: &Plan, stand: &Stand, record: &mut Record) -> Vec<(Step, Outcome)> {
    let course = Course::of(host, plan);
    kr_cli::setup::steps::execute(host, plan, &course, stand, record, false, &mut |_, _| {})
}

/// Writes the search path's block as a run does, for the cases that drive the writer alone and have
/// no course to give it the right to change something. The constructor of that right exists under
/// the crate's `testing` feature only, and this is the one place that calls it.
fn add_block(profile: &Profile, home: &Path, directory: &Path) -> Result<Added, Shown> {
    path::add(profile, home, directory, Go::for_the_writer_alone())
}

/// A temporary home folder, with the programs a person's search path holds.
struct World {
    dir: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let world = Self {
            dir: tempfile::tempdir().expect("a temporary folder"),
        };
        for folder in ["home", "state", "bin", "outside"] {
            fs::create_dir_all(world.dir.path().join(folder)).expect("a folder");
        }
        // The state folder of a host is owner only, whatever the umask of the program that runs
        // the case: every command of the host refuses one that others can use.
        fs::set_permissions(world.state(), fs::Permissions::from_mode(0o700)).expect("a mode");
        world
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn outside(&self) -> PathBuf {
        self.dir.path().join("outside")
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn program(&self, name: &str) {
        let file = self.dir.path().join("bin").join(name);
        fs::write(&file, "#!/bin/sh\n").expect("a program");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("a mode");
    }

    fn host(&self) -> Host {
        Host {
            home: self.home(),
            shell: Some("zsh".to_owned()),
            layout: HomeLayout {
                home: self.home(),
                zdotdir: None,
                xdg_config_home: None,
                powershell: None,
            },
            search_path: vec![self.dir.path().join("bin")],
            kr_directory: self.dir.path().join("store").join("current").join("bin"),
            in_store: true,
            state_root: self.state(),
            root: false,
            macos: false,
            supported: true,
            in_session: false,
            machine: Machine {
                battery: false,
                desktop: false,
                remote: false,
                uid: 1000,
            },
            telling: None,
        }
    }

    fn with_everything(&self) -> Host {
        for name in ["git", "claude", "codex"] {
            self.program(name);
        }
        self.host()
    }

    fn zshrc(&self) -> PathBuf {
        self.home().join(".zshrc")
    }
}

fn yes() -> Plan {
    Plan::new(&[], true).expect("a plan")
}

fn asking() -> Plan {
    Plan::new(&[], false).expect("a plan")
}

fn skipping(names: &[&str]) -> Plan {
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    Plan::new(&names, false).expect("a plan")
}

fn outcome(results: &[(Step, Outcome)], step: Step) -> &Outcome {
    &results
        .iter()
        .find(|(one, _)| *one == step)
        .expect("the step ran")
        .1
}

/// The commands of the closing's list, as the lines that the closing prints.
fn next_commands(results: &[(Step, Outcome)]) -> Vec<String> {
    listed(results).iter().map(ToString::to_string).collect()
}

/// Whether `command` stands in the list of commands `list`.
fn has_command(list: &[String], command: &str) -> bool {
    list.iter().any(|one| one == command)
}

fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

fn zshrc_profile(world: &World) -> Profile {
    Profile {
        file: world.zshrc(),
        syntax: Syntax::Posix,
    }
}

/// The record that is kept in the state folder, where one is.
fn found(world: &World) -> Record {
    match Record::read(&world.state()) {
        Loaded::Found(record) => record,
        _ => panic!("a record was expected in the state folder"),
    }
}

const ORIGINAL: &str = "export EDITOR=vi\nalias ll='ls -l'\n";

#[test]
fn the_block_is_written_once() {
    let world = World::new();
    fs::write(world.zshrc(), ORIGINAL).expect("a profile");
    let host = world.with_everything();
    let mut record = Record::default();
    let first = execute(&host, &yes(), &Stand::new(), &mut record);
    assert!(matches!(outcome(&first, Step::Path), Outcome::Done));
    let after_first = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(count(&after_first, path::BEGIN), 1, "{after_first}");
    assert_eq!(count(&after_first, path::END), 1, "{after_first}");
    let second = execute(&host, &yes(), &Stand::new(), &mut record);
    assert!(matches!(outcome(&second, Step::Path), Outcome::AlreadyDone));
    let after_second = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(after_second, after_first, "a second run changes nothing");
    assert_eq!(record.path_files, vec![world.zshrc()]);
}

#[test]
fn other_lines_stay_and_mode_and_file_are_kept() {
    let world = World::new();
    fs::write(world.zshrc(), ORIGINAL).expect("a profile");
    fs::set_permissions(world.zshrc(), fs::Permissions::from_mode(0o600)).expect("a mode");
    let before = fs::metadata(world.zshrc()).expect("metadata");
    let host = world.with_everything();
    execute(&host, &yes(), &Stand::new(), &mut Record::default());
    let after = fs::metadata(world.zshrc()).expect("metadata");
    let text = fs::read_to_string(world.zshrc()).expect("the profile");
    assert!(
        text.starts_with(ORIGINAL),
        "no earlier line changes: {text}"
    );
    assert_eq!(after.mode(), before.mode(), "the mode is kept");
    assert_eq!(after.uid(), before.uid(), "the owner is kept");
    assert_eq!(after.ino(), before.ino(), "the file is not replaced");
    assert!(text.len() > ORIGINAL.len(), "the block is there");
}

#[test]
fn a_link_out_of_home_is_not_followed() {
    let world = World::new();
    let target = world.outside().join("zshrc");
    fs::write(&target, ORIGINAL).expect("a file");
    symlink(&target, world.zshrc()).expect("a link");
    let host = world.with_everything();
    let results = execute(&host, &yes(), &Stand::new(), &mut Record::default());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    assert_eq!(fs::read_to_string(&target).expect("the file"), ORIGINAL);

    // A folder that leads out of home is not followed either, and nothing is made below it.
    let world = World::new();
    let away = world.outside().join("config");
    fs::create_dir_all(&away).expect("a folder");
    symlink(&away, world.home().join(".config")).expect("a link");
    let mut host = world.with_everything();
    host.shell = Some("fish".to_owned());
    let results = execute(&host, &yes(), &Stand::new(), &mut Record::default());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    assert!(
        fs::read_dir(&away).expect("the folder").next().is_none(),
        "nothing is made below the link"
    );
}

#[test]
fn a_link_that_stays_in_home_is_followed() {
    let world = World::new();
    let target = world.home().join("dotfiles-zshrc");
    fs::write(&target, ORIGINAL).expect("a file");
    symlink(&target, world.zshrc()).expect("a link");
    let profile = zshrc_profile(&world);
    let added = add_block(&profile, &world.home(), Path::new("/opt/kr/bin")).expect("added");
    assert_eq!(added, Added::Written);
    let text = fs::read_to_string(&target).expect("the file");
    assert!(text.starts_with(ORIGINAL), "{text}");
    assert!(matches!(
        path::holds(text.as_bytes(), &profile, Path::new("/opt/kr/bin")),
        Ok(path::Held::Yes)
    ));
    assert!(
        fs::symlink_metadata(world.zshrc())
            .expect("metadata")
            .file_type()
            .is_symlink(),
        "the link stays a link"
    );
}

#[test]
fn the_block_comes_out_exactly() {
    let directory = Path::new("/opt/kr/bin");
    let block = path::block(Syntax::Posix, directory).expect("a block");
    let profile = Profile {
        file: PathBuf::from("profile"),
        syntax: Syntax::Posix,
    };
    // The bytes of the block: a line feed, then the marks' lines and the line between them, each
    // ended by a line feed.
    assert_eq!(path::addition(&block), format!("\n{block}"));
    assert_eq!(
        block,
        format!(
            "{}\n{}\n{}\n",
            path::BEGIN,
            path::line(Syntax::Posix, directory).expect("a line"),
            path::END
        )
    );
    // Every file comes back as it was: the empty one, the one with no final line feed and the one
    // with CRLF line ends too.
    for text in [
        "",
        ORIGINAL,
        "one\n\ntwo\n",
        "no final line feed",
        "\n",
        "one\r\ntwo\r\n",
        "one\r\ntwo",
    ] {
        let with = format!("{text}{}", path::addition(&block));
        assert!(
            matches!(
                path::holds(with.as_bytes(), &profile, directory),
                Ok(path::Held::Yes)
            ),
            "{with}"
        );
        let without = path::without_block(with.as_bytes(), &block).expect("the exact block");
        assert_eq!(without, text.as_bytes(), "{with:?}");
    }
    // Lines that the person adds above the block, after setup wrote it into an empty file, stay
    // whole when the block comes out: no two of their lines are joined.
    let into_empty = path::addition(&block);
    let above = format!("export A=1\nexport B=2\n{into_empty}");
    let without = path::without_block(above.as_bytes(), &block).expect("the exact block");
    assert_eq!(without, b"export A=1\nexport B=2\n");
    let one_line = format!("export A=1{into_empty}");
    let without = path::without_block(one_line.as_bytes(), &block).expect("the exact block");
    assert_eq!(without, b"export A=1");
    // A block that stands at the end with no final line feed is the block too.
    let unended = format!("{ORIGINAL}\n{}", block.trim_end());
    assert!(matches!(
        path::holds(unended.as_bytes(), &profile, directory),
        Ok(path::Held::Yes)
    ));
    assert_eq!(
        path::without_block(unended.as_bytes(), &block).expect("the block"),
        ORIGINAL.as_bytes()
    );
    let plain = path::without_block(ORIGINAL.as_bytes(), &block).expect("no block");
    assert_eq!(plain, ORIGINAL.as_bytes());
    // Doubled and reversed marks are refused with words, and nothing is changed.
    let doubled = format!("{ORIGINAL}{block}{block}");
    assert!(path::holds(doubled.as_bytes(), &profile, directory).is_err());
    assert!(path::without_block(doubled.as_bytes(), &block).is_err());
    let reversed = format!("{ORIGINAL}{}\n{}\n", path::END, path::BEGIN);
    assert!(path::holds(reversed.as_bytes(), &profile, directory).is_err());
    assert!(path::without_block(reversed.as_bytes(), &block).is_err());
    // Marks in order that hold another directory's block, or other lines, are not this block.
    let other = path::block(Syntax::Posix, Path::new("/opt/other/bin")).expect("a block");
    let of_another = format!("{ORIGINAL}{other}");
    let Ok(path::Held::Another(words)) = path::holds(of_another.as_bytes(), &profile, directory)
    else {
        panic!("a block for another directory is not this one");
    };
    let words = words.to_string();
    assert!(
        words.contains("/opt/other/bin") && words.contains("/opt/kr/bin"),
        "{words}"
    );
    assert!(!words.contains("already"), "{words}");
    let other_lines = format!("{ORIGINAL}{}\necho hello\n{}\n", path::BEGIN, path::END);
    assert!(matches!(
        path::holds(other_lines.as_bytes(), &profile, directory),
        Ok(path::Held::Another(_))
    ));
    // Any other form of the marks is refused with words and changes nothing.
    let changed = block.replace("export PATH", "export OTHER");
    let edited = format!("{ORIGINAL}{changed}");
    assert!(path::without_block(edited.as_bytes(), &block).is_err());
    let lone = format!("{ORIGINAL}{}\nmy own line\n", path::BEGIN);
    assert!(path::without_block(lone.as_bytes(), &block).is_err());
    let fish = path::block(Syntax::Fish, Path::new("/opt/kr/bin")).expect("a block");
    assert!(!fish.contains("fish_add_path"), "{fish}");
    assert!(
        fish.contains("set -gx PATH \"/opt/kr/bin\" $PATH"),
        "{fish}"
    );
}

#[test]
fn a_directory_a_line_cannot_hold_writes_nothing() {
    for bad in [
        "/opt/k\"r",
        "/opt/$HOME",
        "/opt/`x`",
        "/opt/a\\b",
        "/opt/a\nb",
        "/opt/a:b",
        "relative",
    ] {
        assert!(
            path::block(Syntax::Posix, Path::new(bad)).is_none(),
            "{bad}"
        );
    }
    let world = World::new();
    let profile = Profile {
        file: world.zshrc(),
        syntax: Syntax::Posix,
    };
    assert!(add_block(&profile, &world.home(), Path::new("/opt/k\"r")).is_err());
    assert!(!world.zshrc().exists(), "no file is made");
}

#[test]
fn the_search_path_of_this_terminal_is_no_evidence_for_the_next_one() {
    let world = World::new();
    world.program("kr");
    let mut host = world.with_everything();
    // This terminal's search path finds this very `kr`, as where an installer or the person set it
    // for this one shell. The profile does not hold the block, and a new terminal would not find kr.
    host.kr_directory = world.dir.path().join("bin");
    let stand = Stand::new();
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Done),
        "the files decide, not this terminal's search path: {:?}",
        outcome(&results, Step::Path)
    );
    let written = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(count(&written, path::BEGIN), 1, "{written}");
}

#[test]
fn a_block_for_another_folder_is_not_this_installations_block() {
    let world = World::new();
    let host = world.with_everything();
    let other = Path::new("/opt/other/bin");
    let profile = zshrc_profile(&world);
    add_block(&profile, &world.home(), other).expect("the block of another folder");
    let before = fs::read(world.zshrc()).expect("the profile");
    let stand = Stand::new();
    let results = run_yes(&host, &stand);
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Pending(_)),
        "a block for another folder is not this one: {:?}",
        outcome(&results, Step::Path)
    );
    let Outcome::Pending(words) = outcome(&results, Step::Path) else {
        panic!("{:?}", outcome(&results, Step::Path));
    };
    let words = words.said();
    let said = stand.said().join("\n");
    for text in [&words, &said] {
        assert!(!text.contains("already hold"), "{text}");
    }
    assert!(words.contains("/opt/other/bin"), "{words}");
    assert!(
        words.contains(&host.kr_directory.display().to_string()),
        "{words}"
    );
    assert!(
        words.contains("export PATH="),
        "the line to put there: {words}"
    );
    assert_eq!(fs::read(world.zshrc()).expect("the profile"), before);
    // Marks in order with other lines between them are no block of this installation either.
    fs::write(
        world.zshrc(),
        format!("{}\necho hello\n{}\n", path::BEGIN, path::END),
    )
    .expect("a profile");
    let results = run_yes(&host, &Stand::new());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Pending(_)));
}

/// The block of this folder, whole, with the line ends that an editor makes: setup says that the line
/// ends were changed, names the folder once, and writes nothing.
#[test]
fn a_block_whose_line_ends_were_changed_is_said_so_and_left_alone() {
    let world = World::new();
    let host = world.with_everything();
    let block = path::block(Syntax::Posix, &host.kr_directory).expect("a block");
    let before = format!("{ORIGINAL}{}", block.replace('\n', "\r\n")).into_bytes();
    fs::write(world.zshrc(), &before).expect("a profile");
    let stand = Stand::new();
    let results = run_yes(&host, &stand);
    let Outcome::Pending(words) = outcome(&results, Step::Path) else {
        panic!("{:?}", outcome(&results, Step::Path));
    };
    let words = words.said();
    assert!(words.contains("line ends"), "{words}");
    let directory = host.kr_directory.display().to_string();
    assert_eq!(
        count(&words, &directory),
        1,
        "the folder is named once: {words}"
    );
    assert!(!words.contains(" not for "), "{words}");
    assert_eq!(fs::read(world.zshrc()).expect("the profile"), before);
}

#[test]
fn the_profile_is_the_shells_own() {
    let world = World::new();
    let home = world.home();
    let layout = |zdotdir: Option<&Path>, xdg: Option<&Path>| HomeLayout {
        home: home.clone(),
        zdotdir: zdotdir.map(Path::to_path_buf),
        xdg_config_home: xdg.map(Path::to_path_buf),
        powershell: None,
    };
    let files = |layout: &HomeLayout, shell: Option<&str>, macos: bool| match path::choose(
        layout, shell, macos,
    ) {
        Choice::Files(files) => files.into_iter().map(|profile| profile.file).collect(),
        Choice::ByHand => Vec::new(),
    };
    let plain = layout(None, None);
    assert_eq!(files(&plain, Some("zsh"), true), vec![home.join(".zshrc")]);
    // The directory that zsh reads its files from is `ZDOTDIR`, where one is set.
    let dots = world.dir.path().join("dots");
    assert_eq!(
        files(&layout(Some(&dots), None), Some("zsh"), false),
        vec![dots.join(".zshrc")]
    );
    // Linux: a login bash and a bash that is not a login shell both find the block.
    assert_eq!(
        files(&plain, Some("bash"), false),
        vec![home.join(".bashrc"), home.join(".bash_profile")]
    );
    // A Mac: the one file that a Terminal window reads, which is `.bash_profile` where no login
    // file is there.
    assert_eq!(
        files(&plain, Some("bash"), true),
        vec![home.join(".bash_profile")]
    );
    let xdg = world.dir.path().join("xdg");
    assert_eq!(
        files(&layout(None, Some(&xdg)), Some("fish"), false),
        vec![xdg.join("fish/config.fish")]
    );
    assert_eq!(
        files(&plain, Some("fish"), false),
        vec![home.join(".config/fish/config.fish")]
    );
    // A shell that reads none of these files gets nothing written.
    for shell in [Some("tcsh"), Some("csh"), Some("nu"), Some("xonsh"), None] {
        assert!(matches!(path::choose(&plain, shell, false), Choice::ByHand));
    }
}

#[test]
fn call_argument_lists_are_fixed() {
    let table = [
        (Call::ShellStatus, "shell status --json"),
        (Call::ShellInstall, "shell install"),
        (Call::StartupShow, "host startup --json"),
        (Call::StartupStandalone, "host startup --set standalone"),
        (Call::NetworkJoin, "host network --join"),
        (Call::NetworkShow, "host network --json"),
        (
            Call::SkillStatus(Agent::ClaudeCode),
            "skill status --agent claude-code --scope user --json",
        ),
        (
            Call::SkillInstall(Agent::ClaudeCode),
            "skill install --from-setup --agent claude-code --scope user --json",
        ),
        (
            Call::SkillInstall(Agent::Codex),
            "skill install --from-setup --agent codex --scope user --json",
        ),
        (Call::Pair, "pair"),
        (Call::DeviceList, "device list --json"),
        (Call::AccountShow, "account show --json"),
        (Call::AccountSignIn, "account sign-in --json"),
        (Call::Restart, "host restart"),
        (Call::PowerShow, "host power --json"),
        (Call::PowerMains, "host power --set mains_only"),
        (Call::LoginItemStatus, "host login-item status --json"),
        (Call::LoginItemInstall, "host login-item install"),
        (Call::StartupBoot, "host startup --set service --boot"),
        (Call::LingerStatus, "host linger --json"),
        (Call::LingerEnable, "host linger --enable --json"),
        (
            Call::TerminalProfileStatus,
            "host terminal-profile status --json",
        ),
        (
            Call::TerminalProfileInstall(ProfileTerminal::Iterm2),
            "host terminal-profile install iterm2 --json",
        ),
        (
            Call::TerminalProfileInstall(ProfileTerminal::GnomeTerminal),
            "host terminal-profile install gnome-terminal --json",
        ),
    ];
    for (call, words) in table {
        assert_eq!(call.arguments().join(" "), words, "{call:?}");
    }
}

#[test]
fn each_step_runs_the_fixed_list_of_its_step() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new();
    execute(&host, &asking(), &stand, &mut Record::default());
    let words: Vec<String> = stand
        .calls()
        .iter()
        .map(|call| call.arguments().join(" "))
        .collect();
    assert_eq!(
        words,
        [
            "shell status --json",
            "shell install",
            "host startup --json",
            "host startup --set standalone",
            "host network --join",
            // The start reads whether a daemon answers, then starts one.
            "host power --json",
            "host restart",
            // The boot step reads the start; the stand-in holds no record of the keys, so the boot
            // step is not done and the lingering step, which follows it, reads nothing.
            "host startup --json",
            // The power step reads the setting at its own time, after the host runs, then sets it.
            "host power --json",
            "host power --set mains_only",
            // The terminals step reads what the programs and the host hold; no program is found.
            "host terminal-profile status --json",
            "skill status --agent claude-code --scope user --json",
            "skill install --from-setup --agent claude-code --scope user --json",
            "skill status --agent codex --scope user --json",
            "skill install --from-setup --agent codex --scope user --json",
            // The sign-in reads where it stands, starts the sign-in, and reads until it stands.
            "account show --json",
            "account sign-in --json",
            "account show --json",
            // The pairing reads whether a device is paired, then starts.
            "device list --json",
        ]
    );
}

#[test]
fn root_changes_nothing_and_says_so() {
    let world = World::new();
    let mut host = world.with_everything();
    host.root = true;
    let stand = Stand::new();
    let mut record = Record::default();
    let results = execute(&host, &yes(), &stand, &mut record);
    assert!(
        stand.calls().is_empty(),
        "no command runs: {:?}",
        stand.calls()
    );
    assert!(stand.attached().is_empty() && stand.asks() == 0);
    assert!(!world.zshrc().exists(), "no profile is made");
    assert_eq!(record, Record::default());
    assert!(
        results
            .iter()
            .all(|(_, outcome)| matches!(outcome, Outcome::Refused(_)))
    );
    let said = stand.said().join("\n");
    assert!(said.contains("does not run as root"), "{said}");
    assert!(said.contains("Nothing was changed"), "{said}");
}

#[test]
fn a_system_without_a_host_changes_nothing() {
    let world = World::new();
    let mut host = world.with_everything();
    host.supported = false;
    let stand = Stand::new();
    let results = execute(&host, &yes(), &stand, &mut Record::default());
    assert!(stand.calls().is_empty() && stand.attached().is_empty());
    assert!(!world.zshrc().exists());
    assert!(
        results
            .iter()
            .all(|(_, outcome)| matches!(outcome, Outcome::Refused(_)))
    );
}

#[test]
fn a_skipped_step_changes_nothing() {
    for step in Step::ALL {
        let world = World::new();
        let host = world.with_everything();
        let stand = Stand::new();
        let results = execute(
            &host,
            &skipping(&[step.id()]),
            &stand,
            &mut Record::default(),
        );
        assert!(
            matches!(outcome(&results, step), Outcome::Skipped),
            "{}",
            step.id()
        );
        let own = |call: &Call| match call {
            Call::ShellStatus | Call::ShellInstall => step == Step::Shell,
            Call::StartupStandalone => step == Step::Startup,
            Call::NetworkJoin => step == Step::Network,
            Call::SkillStatus(_) | Call::SkillInstall(_) => step == Step::Agents,
            Call::Pair | Call::DeviceList => step == Step::Pair,
            Call::AccountShow | Call::AccountSignIn | Call::NetworkShow => step == Step::Account,
            Call::Restart => step == Step::Start,
            Call::PowerMains => step == Step::Power,
            Call::LoginItemStatus | Call::LoginItemInstall => step == Step::Login,
            Call::StartupBoot => step == Step::Boot,
            Call::LingerStatus | Call::LingerEnable => step == Step::Linger,
            Call::TerminalProfileStatus | Call::TerminalProfileInstall(_) => {
                step == Step::Terminals
            }
            // Read by more than one step.
            Call::StartupShow | Call::PowerShow => false,
        };
        assert!(
            stand.calls().iter().all(|call| !own(call)),
            "{} ran: {:?}",
            step.id(),
            stand.calls()
        );
        assert!(
            stand.attached().iter().all(|call| !own(call)),
            "{} ran attached: {:?}",
            step.id(),
            stand.attached()
        );
        if step == Step::Path {
            assert!(!world.zshrc().exists(), "the skipped path step wrote");
        }
    }
    let world = World::new();
    let everything: Vec<&str> = Step::ALL.iter().map(|step| step.id()).collect();
    let stand = Stand::new();
    execute(
        &world.with_everything(),
        &skipping(&everything),
        &stand,
        &mut Record::default(),
    );
    assert!(stand.calls().is_empty() && stand.attached().is_empty());
    assert_eq!(stand.asks(), 0);
    assert!(!world.zshrc().exists());
}

#[test]
fn a_name_that_is_not_a_step_is_refused() {
    let names = vec!["pathh".to_owned()];
    assert!(Plan::new(&names, false).is_err());
    // The step is `terminals`; the singular, which is the profile's own command, is no step.
    let names = vec!["terminal".to_owned()];
    assert!(Plan::new(&names, false).is_err());
}

#[test]
fn yes_and_a_run_at_the_keyboard_do_the_same_steps() {
    let world = World::new();
    let host = world.with_everything();
    let by_yes = Stand::new();
    execute(&host, &yes(), &by_yes, &mut Record::default());
    assert_eq!(by_yes.asks(), 0, "--yes waits for nothing");

    let world = World::new();
    let host = world.with_everything();
    let by_hand = Stand::new();
    execute(&host, &asking(), &by_hand, &mut Record::default());
    // `--yes` stops before the sign-in, which needs the person at the keyboard, and answers no to
    // the steps that start the host by itself or change the power policy: the run at the keyboard
    // does those, and every other action is the same.
    let others: Vec<Call> = by_hand
        .actions()
        .into_iter()
        .filter(|call| *call != Call::AccountSignIn && !is_start_by_itself_or_power(call))
        .collect();
    assert_eq!(by_yes.actions(), others);
    assert!(by_hand.actions().contains(&Call::AccountSignIn));
    assert!(by_hand.actions().contains(&Call::PowerMains));
    assert!(!by_yes.actions().contains(&Call::PowerMains));
    assert!(!by_yes.actions().contains(&Call::AccountSignIn));
    assert!(by_yes.actions().contains(&Call::ShellInstall));
}

#[test]
fn a_second_run_changes_nothing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new();
    let mut record = Record::default();
    execute(&host, &yes(), &stand, &mut record);
    let first = stand.actions().len();
    assert!(first > 0);
    record.write(&world.state()).expect("the record");
    let mut record = found(&world);
    let results = execute(&host, &yes(), &stand, &mut record);
    assert_eq!(stand.actions().len(), first, "a second run acts on nothing");
    for step in [
        Step::Path,
        Step::Shell,
        Step::Startup,
        Step::Network,
        Step::Agents,
    ] {
        assert!(
            matches!(outcome(&results, step), Outcome::AlreadyDone),
            "{}: {:?}",
            step.id(),
            outcome(&results, step)
        );
    }
}

#[test]
fn no_step_says_what_it_does_before_it_acts_and_no_step_reads_the_input() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new();
    execute(&host, &asking(), &stand, &mut Record::default());
    // After the opening no step waits for the person: the steps ask nothing.
    assert_eq!(stand.asks(), 0, "{:?}", stand.events.borrow());
    let said = stand.said().join("\n");
    for old in [
        "[Y/n]",
        "[y/N]",
        "Runs `kr",
        "Adds one marked block",
        "Check this system",
    ] {
        assert!(!said.contains(old), "{old}: {said}");
    }
}

#[test]
fn a_network_that_cannot_be_joined_is_pending_and_the_run_goes_on() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().failing("kr host network --join");
    let results = execute(&host, &yes(), &stand, &mut Record::default());
    let network = outcome(&results, Step::Network);
    assert!(matches!(network, Outcome::Pending(_)), "{network:?}");
    assert!(!network.fails());
    assert!(
        network
            .detail()
            .expect("a detail")
            .to_string()
            .contains("kr host network --join")
    );
    assert!(
        stand.calls().contains(&Call::SkillInstall(Agent::Codex)),
        "the later steps still run"
    );
}

#[test]
fn a_failed_command_names_what_to_run() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().failing("kr shell install");
    let results = execute(&host, &yes(), &stand, &mut Record::default());
    let shell = outcome(&results, Step::Shell);
    assert!(shell.fails(), "{shell:?}");
    assert!(
        shell
            .detail()
            .expect("a detail")
            .to_string()
            .contains("kr shell install")
    );
    let mut record = Record::default();
    record.note(Step::Shell, shell);
    assert!(!record.holds(Step::Shell), "a failed step is not recorded");
}

#[test]
fn a_run_at_the_keyboard_starts_the_host_by_itself_and_keeps_it_awake_on_mains_power_only() {
    let world = World::new();
    let mut host = world.with_everything();
    host.machine = Machine {
        battery: true,
        desktop: true,
        remote: false,
        uid: 1000,
    };
    // First a host that has chosen the directory for its keys, so that the boot start is made;
    // then one whose boot start is chosen and lingering is off. A run at the keyboard takes every
    // step that can enable something, and the power call is the one for mains power. A run under
    // `--yes` takes none of those four steps, and waits for nothing.
    for held in [&["keys-directory"][..], &["keys-directory", "boot"][..]] {
        let make = || {
            held.iter()
                .fold(Stand::new(), |stand, fact| stand.holding(fact))
        };
        let by_yes = make();
        execute(&host, &yes(), &by_yes, &mut Record::default());
        let by_hand = make();
        execute(&host, &asking(), &by_hand, &mut Record::default());
        assert_eq!(by_yes.asks(), 0, "--yes waits for nothing");
        assert!(
            !by_yes.calls().iter().any(is_start_by_itself_or_power),
            "--yes changes none of the four: {:?}",
            by_yes.calls()
        );
        let actions = by_hand.actions();
        for call in [Call::LoginItemInstall, Call::LingerEnable, Call::PowerMains] {
            assert!(actions.contains(&call), "{call:?}: {actions:?}");
        }
        assert_eq!(
            actions.contains(&Call::StartupBoot),
            !held.contains(&"boot"),
            "{actions:?}"
        );
        for stand in [&by_yes, &by_hand] {
            assert!(
                stand
                    .calls()
                    .iter()
                    .all(|call| !call.arguments().contains(&"battery_too")),
                "the battery choice is never made: {:?}",
                stand.calls()
            );
        }
    }
}

/// The plan that runs only `kept`.
fn only(kept: &[Step], yes: bool) -> Plan {
    let skipped: Vec<String> = Step::ALL
        .into_iter()
        .filter(|step| !kept.contains(step))
        .map(|step| step.id().to_owned())
        .collect();
    Plan::new(&skipped, yes).expect("a plan")
}

/// A Linux host with the machine facts given.
fn linux(world: &World, desktop: bool, battery: bool) -> Host {
    let mut host = world.host();
    host.machine = Machine {
        battery,
        desktop,
        remote: false,
        uid: 1000,
    };
    host
}

#[test]
fn boot_is_offered_only_where_the_record_names_the_directory() {
    let world = World::new();
    let host = linux(&world, false, false);
    for (fact, offered, pending) in [
        (Some("keys-directory"), true, false),
        (Some("keys-keyring"), false, false),
        (Some("keys-not_chosen"), false, true),
        (Some("keys-unreadable"), false, true),
        (None, false, true),
    ] {
        let stand = fact.map_or_else(Stand::new, |fact| Stand::new().holding(fact));
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let boot = outcome(&results, Step::Boot);
        let started = stand.calls().contains(&Call::StartupBoot);
        assert_eq!(started, offered, "{fact:?}: {:?}", stand.calls());
        assert_eq!(
            matches!(
                boot,
                Outcome::Pending(_) | Outcome::Blocked(_) | Outcome::CouldNotRead(_)
            ),
            pending,
            "{fact:?}: {boot:?}"
        );
        assert_eq!(matches!(boot, Outcome::Done), offered, "{fact:?}: {boot:?}");
    }
    // macOS has no boot start and the record is not read at all.
    let mut mac = linux(&world, true, false);
    mac.macos = true;
    let stand = Stand::new().holding("keys-directory");
    let results = execute(
        &mac,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Boot), Outcome::NotNeeded));
    assert!(stand.calls().is_empty());
}

#[test]
fn power_is_set_to_mains_power_only_and_never_to_the_battery_too() {
    let world = World::new();
    let host = linux(&world, false, true);
    // Only a run at the keyboard changes the power policy: `--yes` declines the step.
    for yes_plan in [false, true] {
        let stand = Stand::new().holding("daemon");
        let results = execute(
            &host,
            &only(&[Step::Power], yes_plan),
            &stand,
            &mut Record::default(),
        );
        assert!(
            stand
                .calls()
                .iter()
                .all(|call| !call.arguments().contains(&"battery_too")),
            "the battery choice is never made: {:?}",
            stand.calls()
        );
        let changes: Vec<Call> = stand
            .calls()
            .into_iter()
            .filter(|call| matches!(call, Call::PowerMains))
            .collect();
        if yes_plan {
            assert!(
                changes.is_empty(),
                "--yes leaves the power policy: {changes:?}"
            );
            assert!(matches!(outcome(&results, Step::Power), Outcome::Declined));
        } else {
            assert_eq!(changes, [Call::PowerMains], "at the keyboard");
            assert!(matches!(outcome(&results, Step::Power), Outcome::Done));
        }
        assert_eq!(stand.asks(), 0, "--yes {yes_plan}");
    }
}

#[test]
fn lingering_is_turned_on_only_where_the_boot_start_is_chosen() {
    let world = World::new();
    let linger = |desktop: bool, held: &[&str], macos: bool| {
        let mut host = linux(&world, desktop, false);
        host.macos = macos;
        let stand = held
            .iter()
            .fold(Stand::new(), |stand, fact| stand.holding(fact));
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let outcome = format!("{:?}", outcome(&results, Step::Linger));
        (outcome, stand.calls())
    };
    // No boot start can be chosen (the keys are in a keyring), no read of lingering. Where the keys
    // are in the owner-only directory, the run chooses the boot start itself and takes lingering
    // with it: the course takes both steps or neither.
    let (outcome, calls) = linger(false, &["keys-keyring"], false);
    assert_eq!(outcome, "NotNeeded");
    assert!(!calls.contains(&Call::LingerStatus) && !calls.contains(&Call::LingerEnable));
    // macOS has no lingering.
    let (outcome, _) = linger(true, &["boot"], true);
    assert_eq!(outcome, "NotNeeded");
    // A boot start is chosen: lingering is turned on, on a server and on a desktop host alike.
    for desktop in [false, true] {
        let (outcome, calls) = linger(desktop, &["boot"], false);
        assert_eq!(outcome, "Done", "desktop {desktop}");
        assert!(calls.contains(&Call::LingerStatus) && calls.contains(&Call::LingerEnable));
    }
    // Already on: left alone.
    let (outcome, calls) = linger(false, &["boot", "linger"], false);
    assert_eq!(outcome, "AlreadyDone");
    assert!(!calls.contains(&Call::LingerEnable));
}

/// How a run of the real `kr host linger --enable --json` is brought to its end by the stand-in
/// login manager of the run.
#[derive(Clone, Copy, Debug)]
enum Ending {
    Recorded,
    AlreadyOn,
    Refused,
    RecordNotWritten,
    Unreadable,
    TakingBackFailed,
}

/// The stand-in login manager: lingering is a word in a file of the run's folder, and files of the
/// folder switch what it does. `refuse` makes an enable fail; `blind` makes the first answer after
/// an enable that was carried out neither yes nor no; `stuck` makes a disable fail.
const LOGINCTL: &str = r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-pager|--no-ask-password) shift ;;
    *) break ;;
  esac
done
case "$1" in
  show-user)
    case "$*" in *--property=Name*) echo kruser; exit 0 ;; esac
    if [ -f "@ROOT@/blind" ] && [ -f "@ROOT@/fresh" ]; then rm -f "@ROOT@/fresh"; echo "?"; exit 0; fi
    read -r value < "@ROOT@/setting"; echo "$value"; exit 0 ;;
  enable-linger)
    if [ -f "@ROOT@/refuse" ]; then exit 1; fi
    echo yes > "@ROOT@/setting"; : > "@ROOT@/logind/kruser"; : > "@ROOT@/fresh"; exit 0 ;;
  disable-linger)
    if [ -f "@ROOT@/stuck" ]; then exit 1; fi
    echo no > "@ROOT@/setting"; rm -f "@ROOT@/logind/kruser"; exit 0 ;;
  *) exit 1 ;;
esac
"#;

/// Runs the real command `kr host linger --enable --json` against the stand-in login manager,
/// ended as `ending` says, and gives what it printed and how it ended: the document that the
/// command itself makes for that end. `None` where the case stands down: on a system other than
/// Linux, and for the superuser.
fn real_enable(ending: Ending) -> Option<Ran> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if !cfg!(target_os = "linux") {
        kr_ipc::testing::stand_down(
            "lingering is a setting of Linux's login manager: the command ends with a usage \
             failure on this system and prints no end",
        );
        return None;
    }
    if kr_ipc::paths::current_uid() == 0 {
        kr_ipc::testing::stand_down("the command refuses the superuser");
        return None;
    }
    let host = kr_ipc::testing::TempHost::create();
    let root = host.root().to_path_buf();
    let tools = root.join("tools");
    for folder in ["tools", "logind", "home"] {
        fs::create_dir_all(root.join(folder)).expect("a folder");
    }
    let stand_in = tools.join("loginctl");
    fs::write(
        &stand_in,
        LOGINCTL.replace("@ROOT@", &root.display().to_string()),
    )
    .expect("the stand-in login manager");
    fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).expect("a mode");
    symlink("/usr/bin/rm", tools.join("rm")).expect("a link to a tool");
    fs::write(
        root.join("setting"),
        if matches!(ending, Ending::AlreadyOn) {
            "yes\n"
        } else {
            "no\n"
        },
    )
    .expect("the setting");
    let state = host.paths().state_root().to_path_buf();
    match ending {
        Ending::Recorded => {}
        Ending::AlreadyOn => fs::write(root.join("logind/kruser"), "").expect("the login file"),
        Ending::Refused => fs::write(root.join("refuse"), "").expect("the refusal"),
        Ending::RecordNotWritten => {
            fs::create_dir_all(&state).expect("the state folder");
            fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).expect("a mode");
        }
        Ending::Unreadable => fs::write(root.join("blind"), "").expect("the unreadable answer"),
        Ending::TakingBackFailed => {
            fs::write(root.join("blind"), "").expect("the unreadable answer");
            fs::write(root.join("stuck"), "").expect("the refusal to turn off");
        }
    }
    let answer = root.join("answer.json");
    let mut command = Command::new(env!("CARGO_BIN_EXE_kr"));
    command
        .args(["host", "linger", "--enable", "--json"])
        .env_clear()
        .env("HOME", root.join("home"))
        .env("PATH", &tools)
        .env("KR_TESTING_LOGIN_FOLDER", root.join("logind"))
        .env(
            kr_ipc::paths::RUNTIME_DIR_VARIABLE,
            host.paths().runtime_root(),
        )
        .env(kr_ipc::paths::STATE_DIR_VARIABLE, &state)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&answer).expect("an answer file"))
        .stderr(Stdio::null());
    // The command gets the temporary folder this test program has, and none where it has none (a
    // hosted runner's temporary folder is `/tmp` itself).
    if let Some(temporary) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", temporary);
    }
    let mut child = command.spawn().expect("the command starts");
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        match child.try_wait().expect("the command can be waited for") {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            None => {
                // This case's own child, not collected yet. It is ended and then looked at for five
                // seconds at most, and never waited for without an end.
                let _ = child.kill();
                let ended = Instant::now() + Duration::from_secs(5);
                while child.try_wait().is_ok_and(|status| status.is_none())
                    && Instant::now() < ended
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                panic!("the command did not end within its bound");
            }
        }
    };
    if state.exists() {
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("a mode");
    }
    Some(Ran {
        ok: status.success(),
        output: fs::read(&answer).unwrap_or_default(),
        ..Ran::default()
    })
}

#[test]
fn setup_says_one_sentence_for_each_end_that_the_command_itself_reports() {
    let world = World::new();
    let host = linux(&world, false, false);
    for (ending, kind, says) in [
        (Ending::Recorded, "Done", ""),
        (Ending::AlreadyOn, "AlreadyDone", ""),
        (
            Ending::Refused,
            "Pending",
            "ask an administrator to run `sudo loginctl enable-linger 1000`",
        ),
        (
            Ending::RecordNotWritten,
            "Failed",
            "could not write the record",
        ),
        (Ending::Unreadable, "Failed", "did not say whether it is on"),
        (
            Ending::TakingBackFailed,
            "Failed",
            "may be on with no record",
        ),
    ] {
        let Some(ran) = real_enable(ending) else {
            return;
        };
        let stand = Stand::new().holding("boot").enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let linger = outcome(&results, Step::Linger);
        let found = match linger {
            Outcome::Done => "Done",
            Outcome::AlreadyDone => "AlreadyDone",
            Outcome::Pending(_) => "Pending",
            Outcome::Failed(_) => "Failed",
            _ => "another",
        };
        assert_eq!(found, kind, "{ending:?}: {linger:?}");
        let said = linger.detail().map(ToString::to_string).unwrap_or_default();
        assert!(said.contains(says), "{ending:?}: {said}");
    }
}

#[test]
fn a_failed_enable_is_told_apart_from_a_refusal_by_the_end_the_command_names() {
    let world = World::new();
    let host = linux(&world, false, false);
    for ending in [
        Ending::RecordNotWritten,
        Ending::Unreadable,
        Ending::TakingBackFailed,
    ] {
        let Some(ran) = real_enable(ending) else {
            return;
        };
        let stand = Stand::new().holding("boot").enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let linger = outcome(&results, Step::Linger);
        assert!(linger.fails(), "{ending:?}: {linger:?}");
        let said = linger.detail().expect("a detail").to_string();
        assert!(
            !said.contains("ask an administrator"),
            "{ending:?}: it is not a refusal by the system: {said}"
        );
    }
}

#[test]
fn a_document_that_setup_cannot_read_is_an_end_of_its_own() {
    let world = World::new();
    let host = linux(&world, false, false);
    let answer = |ok: bool, text: &str| Ran {
        ok,
        output: text.as_bytes().to_vec(),
        ..Ran::default()
    };
    for (what, ran) in [
        ("an empty answer after a success", answer(true, "")),
        ("an empty answer after a failure", answer(false, "")),
        (
            "text that is no document",
            answer(false, "the system refused"),
        ),
        (
            "a document with no end",
            answer(false, r#"{"ok":false,"linger":"off"}"#),
        ),
        (
            "an end that no release names",
            answer(true, r#"{"ok":true,"end":"done"}"#),
        ),
        (
            "a success that names a failure",
            answer(true, r#"{"ok":true,"end":"refused_by_the_system"}"#),
        ),
        (
            "a failure that names a success",
            answer(false, r#"{"ok":false,"end":"turned_on_and_recorded"}"#),
        ),
    ] {
        let stand = Stand::new().holding("boot").enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let linger = outcome(&results, Step::Linger);
        assert!(linger.fails(), "{what}: {linger:?}");
        let said = linger.detail().expect("a detail").to_string();
        assert!(
            said.contains("could not read what") && !said.contains("ask an administrator"),
            "{what}: {said}"
        );
    }
}

#[test]
fn a_refusal_by_the_system_names_the_administrators_command() {
    let world = World::new();
    let host = linux(&world, false, false);
    let Some(refused) = real_enable(Ending::Refused) else {
        return;
    };
    let stand = Stand::new().holding("boot").enabling(refused);
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    let linger = outcome(&results, Step::Linger);
    assert!(
        matches!(linger, Outcome::Pending(_)) && !linger.fails(),
        "{linger:?}"
    );
    let said = linger.detail().expect("a detail").to_string();
    assert!(said.contains("sudo loginctl enable-linger 1000"), "{said}");
    assert!(
        stand.calls().iter().all(|call| matches!(
            call,
            Call::StartupShow | Call::LingerStatus | Call::LingerEnable
        )),
        "{:?}",
        stand.calls()
    );
}

#[test]
fn a_boot_start_whose_lingering_was_refused_is_completed_by_the_next_run() {
    let world = World::new();
    let host = linux(&world, false, false);
    let Some(refused) = real_enable(Ending::Refused) else {
        return;
    };
    let plan = only(&[Step::Boot, Step::Linger], false);
    let mut record = Record::default();
    // The first run makes the boot start, and the system refuses lingering.
    let first = Stand::new().holding("keys-directory").enabling(refused);
    let results = execute(&host, &plan, &first, &mut record);
    assert!(matches!(outcome(&results, Step::Boot), Outcome::Done));
    assert!(matches!(
        outcome(&results, Step::Linger),
        Outcome::Pending(_)
    ));
    assert!(record.holds(Step::Boot) && !record.holds(Step::Linger));
    // The second run finds the boot start in place and lingering off: it takes both steps, leaves
    // the boot start alone and turns lingering on.
    let second = Stand::new().holding("keys-directory").holding("boot");
    let course = Course::of(&host, &plan);
    assert!(course.takes(Step::Boot) && course.takes(Step::Linger));
    let results = execute(&host, &plan, &second, &mut record);
    assert!(matches!(
        outcome(&results, Step::Boot),
        Outcome::AlreadyDone
    ));
    assert!(matches!(outcome(&results, Step::Linger), Outcome::Done));
    let actions = second.actions();
    assert!(
        actions.contains(&Call::LingerEnable) && !actions.contains(&Call::StartupBoot),
        "{actions:?}"
    );
    assert!(record.holds(Step::Boot) && record.holds(Step::Linger));
}

#[test]
fn a_half_of_the_boot_pair_that_the_person_turned_off_stays_off() {
    let world = World::new();
    let host = linux(&world, false, false);
    // The record holds both halves of an earlier run. Then the boot start was turned off, or the
    // boot start stands and lingering was turned off.
    for (what, held) in [
        ("the boot start", vec!["keys-directory"]),
        ("lingering", vec!["keys-directory", "boot"]),
    ] {
        let mut record = Record::default();
        record.note(Step::Boot, &Outcome::Done);
        record.note(Step::Linger, &Outcome::Done);
        let stand = held
            .iter()
            .fold(Stand::new(), |stand, fact| stand.holding(fact));
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut record,
        );
        for step in [Step::Boot, Step::Linger] {
            let came = outcome(&results, step);
            assert!(
                matches!(came, Outcome::LeftOff(_)),
                "{what} turned off, {}: {came:?}",
                step.id()
            );
        }
        let actions = stand.actions();
        assert!(
            !actions.contains(&Call::StartupBoot) && !actions.contains(&Call::LingerEnable),
            "{what}: {actions:?}"
        );
    }
}

#[test]
fn a_failed_enable_is_said_by_the_end_the_command_names_and_setup_asks_the_system_nothing_after_it()
{
    let world = World::new();
    let host = linux(&world, false, false);
    for (ending, says) in [
        (
            Ending::TakingBackFailed,
            "may be on with no record that kr host linger turned it on",
        ),
        (
            Ending::Unreadable,
            "because the system did not say whether it is on",
        ),
    ] {
        let Some(ran) = real_enable(ending) else {
            return;
        };
        let stand = Stand::new().holding("boot").enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let linger = outcome(&results, Step::Linger);
        assert!(linger.fails(), "{ending:?}: {linger:?}");
        let said = linger.detail().expect("a detail").to_string();
        assert!(said.contains(says), "{ending:?}: {said}");
        assert!(
            !said.contains("ask an administrator"),
            "{ending:?}: it is not a refusal by the system: {said}"
        );
        assert_eq!(
            stand.calls().last(),
            Some(&Call::LingerEnable),
            "{ending:?}: the enable is the last call: {:?}",
            stand.calls()
        );
    }
}

#[test]
fn an_enable_that_fails_and_prints_no_document_is_neither_a_refusal_nor_a_success() {
    let world = World::new();
    let host = linux(&world, false, false);
    let stand = Stand::new()
        .holding("boot")
        .failing("kr host linger --enable");
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    let linger = outcome(&results, Step::Linger);
    assert!(linger.fails(), "{linger:?}");
    let said = linger.detail().expect("a detail").to_string();
    assert!(
        said.contains("could not read what `kr host linger --enable` did"),
        "{said}"
    );
    assert!(
        !said.contains("ask an administrator"),
        "it is not a refusal by the system: {said}"
    );
}

#[test]
fn the_end_of_an_enable_is_read_from_its_output_alone_and_a_failure_shows_both_streams() {
    let world = World::new();
    let host = linux(&world, false, false);
    // A command that went well and wrote a notice on its errors: the document is its output, and
    // the notice does not spoil it.
    let stand = Stand::new().holding("boot").enabling(Ran {
        ok: true,
        output: br#"{"ok":true,"linger":"on","changed":true,"end":"turned_on_and_recorded"}"#
            .to_vec(),
        errors: b"a notice on the errors\n".to_vec(),
    });
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    let linger = outcome(&results, Step::Linger);
    assert!(matches!(linger, Outcome::Done), "{linger:?}");
    assert!(
        stand
            .said()
            .iter()
            .all(|line| !line.contains("a notice on the errors")),
        "nothing is shown of a command that went well: {:?}",
        stand.said()
    );
    // A command that failed shows the sentence of its document and what it wrote on its errors,
    // never the raw document, and the step still reads the end that the document names.
    let stand = Stand::new().holding("boot").enabling(Ran {
        ok: false,
        output: br#"{"ok":false,"code":"refused","message":"the system refused to turn lingering on","exit_code":1,"end":"refused_by_the_system"}"#
            .to_vec(),
        errors: b"access denied by the system\n".to_vec(),
    });
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    let linger = outcome(&results, Step::Linger);
    let said = linger.detail().expect("a detail").to_string();
    assert!(said.contains("sudo loginctl enable-linger 1000"), "{said}");
    let lines = stand.said();
    for shown in [
        "the system refused to turn lingering on",
        "access denied by the system",
    ] {
        assert!(lines.iter().any(|line| line == shown), "{shown}: {lines:?}");
    }
    assert!(
        lines.iter().all(|line| !line.contains(r#""ok""#)),
        "the raw document is not shown: {lines:?}"
    );
}

#[test]
fn a_failed_restart_shows_what_the_command_wrote_on_both_streams() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().failing_with(
        "kr host restart",
        "the daemon was asked to start",
        "no key could be read",
    );
    let results = execute(
        &host,
        &only(&[Step::Start], false),
        &stand,
        &mut Record::default(),
    );
    assert!(outcome(&results, Step::Start).fails());
    let said = stand.said();
    for shown in ["the daemon was asked to start", "no key could be read"] {
        assert!(said.iter().any(|line| line == shown), "{shown}: {said:?}");
    }
}

#[test]
fn a_failed_sign_in_says_the_sentence_of_its_failure_and_shows_no_raw_document() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().failing_with(
        "kr account sign-in",
        r#"{"ok":false,"code":"unreachable","message":"the account service did not answer","exit_code":1}"#,
        "",
    )
    .holding("daemon");
    execute(
        &host,
        &only(&[Step::Account], false),
        &stand,
        &mut Record::default(),
    );
    let said = stand.said();
    assert!(
        said.iter()
            .any(|line| line == "the account service did not answer"),
        "{said:?}"
    );
    assert!(
        said.iter().all(|line| !line.contains(r#""ok""#)),
        "the raw document is not shown: {said:?}"
    );
    assert!(
        said.iter()
            .all(|line| !line.contains("run it yourself to see why")),
        "{said:?}"
    );
}

#[test]
fn where_no_user_manager_answers_the_boot_step_says_nothing_to_do_and_asks_nothing() {
    let world = World::new();
    let host = linux(&world, false, false);
    let stand = Stand::new().holding("keys-directory").holding("no-manager");
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert!(
        matches!(outcome(&results, Step::Boot), Outcome::NotNeeded),
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert!(
        !stand.calls().contains(&Call::StartupBoot),
        "nothing is asked and nothing runs: {:?}",
        stand.calls()
    );
}

#[test]
fn a_boot_start_that_the_manager_does_not_say_is_enabled_is_made_again() {
    let world = World::new();
    let host = linux(&world, false, false);
    let held = || {
        Stand::new()
            .holding("keys-directory")
            .holding("boot-unenabled")
    };
    // The boot command runs again, after both reads of the pair.
    let stand = held();
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert!(
        stand.calls().contains(&Call::StartupBoot),
        "the boot command runs again: {:?}",
        stand.calls()
    );
    assert!(
        matches!(outcome(&results, Step::Boot), Outcome::Done),
        "{:?}",
        outcome(&results, Step::Boot)
    );
}

#[test]
fn the_login_item_is_made_on_a_desktop_and_a_mac_and_left_alone_where_it_stands() {
    let world = World::new();
    let ask = |desktop: bool, macos: bool, held: &[&str]| {
        let mut host = linux(&world, desktop, false);
        host.macos = macos;
        let stand = held
            .iter()
            .fold(Stand::new(), |stand, fact| stand.holding(fact));
        let results = execute(
            &host,
            &only(&[Step::Login], false),
            &stand,
            &mut Record::default(),
        );
        (
            format!("{:?}", outcome(&results, Step::Login)),
            stand.asks(),
            stand.calls(),
            stand.said(),
        )
    };
    let (outcome, pauses, calls, _) = ask(false, false, &[]);
    assert_eq!((outcome.as_str(), pauses), ("NotNeeded", 0));
    assert!(calls.is_empty(), "a server has no login item: {calls:?}");
    let (outcome, pauses, calls, _) = ask(true, false, &[]);
    assert_eq!((outcome.as_str(), pauses), ("Done", 0));
    assert!(calls.contains(&Call::LoginItemInstall));
    let (outcome, pauses, calls, said) = ask(true, true, &[]);
    assert_eq!((outcome.as_str(), pauses), ("Done", 0));
    assert!(calls.contains(&Call::LoginItemInstall));
    assert_eq!(said, ["Login item installed."]);
    let (outcome, pauses, calls, _) = ask(true, true, &["login"]);
    assert_eq!((outcome.as_str(), pauses), ("AlreadyDone", 0));
    assert!(!calls.contains(&Call::LoginItemInstall));
}

#[test]
fn the_machine_facts_are_read_from_what_the_system_names() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let supply = |name: &str, kind: &str, scope: Option<&str>| {
        let one = dir.path().join(name);
        fs::create_dir_all(&one).expect("a supply");
        fs::write(one.join("type"), format!("{kind}\n")).expect("a type");
        if let Some(scope) = scope {
            fs::write(one.join("scope"), format!("{scope}\n")).expect("a scope");
        }
    };
    assert!(
        !battery_in(&dir.path().join("missing")),
        "no folder, no battery"
    );
    assert!(!battery_in(dir.path()), "an empty folder holds no battery");
    supply("AC", "Mains", None);
    supply("hid-mouse", "Battery", Some("Device"));
    assert!(!battery_in(dir.path()), "mains and a mouse are no battery");
    supply("BAT0", "Battery", Some("System"));
    assert!(battery_in(dir.path()), "a system battery is one");
    assert!(desktop_named(true, false, None));
    assert!(desktop_named(false, true, None));
    assert!(desktop_named(false, false, Some("wayland")));
    assert!(desktop_named(false, false, Some("x11")));
    assert!(!desktop_named(false, false, Some("tty")));
    assert!(!desktop_named(false, false, None));
}

#[test]
fn an_agent_that_is_not_on_the_search_path_is_left_alone() {
    let world = World::new();
    world.program("git");
    world.program("codex");
    let stand = Stand::new();
    execute(&world.host(), &yes(), &stand, &mut Record::default());
    let agents: Vec<Call> = stand
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::SkillStatus(_) | Call::SkillInstall(_)))
        .collect();
    assert!(
        agents.iter().all(|call| matches!(
            call,
            Call::SkillStatus(Agent::Codex) | Call::SkillInstall(Agent::Codex)
        )),
        "{agents:?}"
    );
    assert!(!agents.is_empty());
}

#[test]
fn an_agent_whose_status_holds_drift_is_offered_the_install_again() {
    let world = World::new();
    world.program("git");
    world.program("codex");
    let installs = |stand: &Stand| {
        stand
            .calls()
            .into_iter()
            .filter(|call| matches!(call, Call::SkillInstall(Agent::Codex)))
            .count()
    };
    // Installed and whole: already connected, no install.
    let whole = Stand::new().holding("codex");
    let results = execute(&world.host(), &yes(), &whole, &mut Record::default());
    assert_eq!(installs(&whole), 0, "an agent that is whole is left alone");
    assert!(matches!(
        outcome(&results, Step::Agents),
        Outcome::AlreadyDone
    ));
    // Installed with a gap: the install is offered again, and it runs.
    let gap = Stand::new().holding("codex").holding("drift-codex");
    execute(&world.host(), &yes(), &gap, &mut Record::default());
    assert_eq!(
        installs(&gap),
        1,
        "an agent with a gap gets the install again"
    );
}

/// How many times the stand-in was told to connect an agent.
fn connections(stand: &Stand) -> usize {
    stand
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::SkillInstall(_)))
        .count()
}

/// The status of an agent that is not installed says `ok: false`, as the command does: that is no
/// answer that could not be read, and the step connects the agent.
#[test]
fn a_status_that_says_not_installed_with_ok_false_connects_the_agent() {
    let world = World::new();
    world.program("git");
    world.program("codex");
    let stand = Stand::new();
    let results = execute(&world.host(), &asking(), &stand, &mut Record::default());
    assert_eq!(connections(&stand), 1, "{:?}", stand.said());
    assert!(
        stand.calls().contains(&Call::SkillInstall(Agent::Codex)),
        "{:?}",
        stand.calls()
    );
    assert!(
        !matches!(outcome(&results, Step::Agents), Outcome::Pending(_)),
        "{:?}",
        outcome(&results, Step::Agents)
    );
}

#[test]
fn an_agent_is_connected_only_where_its_status_is_whole() {
    // The facts of the stand-in's world, and whether the step connects the agent again.
    let states: [(&[&str], usize); 3] = [
        (&["codex"], 0),
        (&["codex", "drift-codex"], 1),
        (&["codex", "damaged-codex"], 1),
    ];
    for (facts, questions) in states {
        let world = World::new();
        world.program("git");
        world.program("codex");
        let mut stand = Stand::new();
        for fact in facts {
            stand = stand.holding(fact);
        }
        let results = execute(&world.host(), &asking(), &stand, &mut Record::default());
        assert_eq!(connections(&stand), questions, "{facts:?}");
        let agents = outcome(&results, Step::Agents);
        if questions == 0 {
            assert!(
                matches!(agents, Outcome::AlreadyDone),
                "{facts:?}: {agents:?}"
            );
        } else {
            assert!(
                !matches!(agents, Outcome::Pending(_)),
                "{facts:?}: {agents:?}"
            );
        }
    }
}

/// The trust step of Codex is the installer's to say, once, where it wrote hook elements (`kr skill
/// install` prints it under "One step is yours:"). Setup's own lines hold it nowhere, and the
/// step is plain done after an install of either agent.
#[test]
fn setup_leaves_the_codex_trust_step_to_the_installer() {
    for agent in ["codex", "claude"] {
        let world = World::new();
        world.program("git");
        world.program(agent);
        let stand = Stand::new();
        let results = execute(&world.host(), &yes(), &stand, &mut Record::default());
        let agents = outcome(&results, Step::Agents);
        assert!(
            matches!(agents, Outcome::Done),
            "{agent}: {}",
            agents.word()
        );
        assert!(agents.detail().is_none(), "{agent}: the step adds no words");
        for line in stand.said() {
            for words in ["Trust all and continue", "Hooks need review"] {
                assert!(!line.contains(words), "{agent}: {line}");
            }
        }
    }
}

#[test]
fn the_check_names_the_way_to_get_git_on_a_mac() {
    let world = World::new();
    world.program("kr");
    let mut host = world.host();
    host.macos = true;
    let stand = Stand::new();
    let results = execute(&host, &skipping(&["path"]), &stand, &mut Record::default());
    assert!(matches!(outcome(&results, Step::Check), Outcome::Done));
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("xcode-select --install")),
        "{:?}",
        stand.said()
    );
}

#[test]
fn the_record_keeps_what_stands() {
    let world = World::new();
    assert!(matches!(Record::read(&world.state()), Loaded::Absent));
    let mut record = Record::default();
    record.note(Step::Shell, &Outcome::Done);
    record.note(Step::Network, &Outcome::Skipped);
    record.path_files = vec![world.zshrc()];
    record.write(&world.state()).expect("written");
    let read = found(&world);
    assert_eq!(read, record);
    assert!(read.holds(Step::Shell));
    assert!(!read.holds(Step::Network));
    let names: Vec<String> = fs::read_dir(world.state())
        .expect("the state folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        names,
        vec!["setup.json".to_owned()],
        "no partial file stays"
    );
    let mode = fs::metadata(world.state().join("setup.json")).expect("metadata");
    assert_eq!(mode.mode() & 0o077, 0, "the record is owner only");
}

#[test]
fn the_pairing_runs_attached_and_setup_reads_how_it_ended() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new();
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert_eq!(
        stand.attached(),
        [Call::Pair],
        "the pairing is attached; the sign-in command reads nothing and is not"
    );
    assert!(
        !stand.calls().contains(&Call::Pair),
        "the pairing is never run through the runner that pipes: {:?}",
        stand.calls()
    );
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Done));
    assert_eq!(stand.asks(), 0, "the pairing asks for no Enter");

    let failing = Stand::new().failing("kr pair");
    let results = execute(&host, &asking(), &failing, &mut Record::default());
    let pair = outcome(&results, Step::Pair);
    assert!(pair.fails(), "{pair:?}");
    assert!(
        pair.detail()
            .expect("a detail")
            .to_string()
            .contains("kr pair")
    );
}

#[test]
fn setup_reads_the_pairings_exit_code() {
    let world = World::new();
    let host = world.with_everything();
    let pair_with = |code: i32| {
        let stand = Stand::new().exiting(code);
        let results = execute(&host, &asking(), &stand, &mut Record::default());
        outcome(&results, Step::Pair).clone()
    };
    // 0 is done.
    assert!(matches!(pair_with(0), Outcome::Done));
    // 10 (cancelled) and 11 (the invitation ended, no new one asked) are later, and the run
    // succeeds.
    for code in [10, 11] {
        let later = pair_with(code);
        assert!(
            matches!(later, Outcome::Pending(_)),
            "{code} is not a failure: {}",
            later.word()
        );
        assert!(!later.fails());
    }
    // 1 fails, and its words say that the phone may be paired and how to look.
    let unknown = pair_with(1);
    assert!(unknown.fails());
    let words = unknown.detail().expect("a detail").to_string();
    assert!(
        words.contains("may be") && words.contains("`kr device list`"),
        "{words}"
    );
    // Each command that the words name is a whole command: the program's own parser takes it as
    // typed, with no argument left out.
    let named: Vec<&str> = words.split('`').skip(1).step_by(2).collect();
    assert_eq!(named, ["kr pair", "kr device list", "kr pair"], "{words}");
    for command in named {
        assert!(
            Cli::try_parse_from(command.split_whitespace()).is_ok(),
            "`{command}` is not a command the program takes: {words}"
        );
    }
    // Every other code is a failure, with the plain words.
    for code in [2, 6, 8, 3] {
        let failed = pair_with(code);
        assert!(failed.fails(), "{code} fails");
        let words = failed.detail().expect("a detail").to_string();
        assert!(words.contains("did not finish"), "{words}");
    }
}

#[test]
fn an_outcome_lists_only_the_commands_still_to_run_in_the_order_of_its_words() {
    let world = World::new();
    // A pairing that could not tell whether the phone was paired: the words name the pairing that
    // ran, and that command is not in the list; the look comes first, then the pairing again.
    let stand = Stand::new().exiting(i32::from(CliError::PAIRING_NOT_KNOWN));
    let results = execute(
        &world.with_everything(),
        &only(&[Step::Start, Step::Pair], false),
        &stand,
        &mut Record::default(),
    );
    assert!(outcome(&results, Step::Pair).fails());
    assert_eq!(next_commands(&results), ["kr device list", "kr pair"]);
    // A lingering whose enable could not be read: the words name the enable that ran, and the list
    // holds the status command alone.
    let host = linux(&world, false, false);
    let stand = Stand::new()
        .holding("boot")
        .failing("kr host linger --enable");
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert!(outcome(&results, Step::Linger).fails());
    assert_eq!(next_commands(&results), ["kr host linger"]);
    // The commands that hold the user's number are made for the run, and stand in the list: the
    // administrator's command, then the setup again; the two commands that look at lingering and
    // turn it off.
    for (end, expected) in [
        (
            "refused_by_the_system",
            vec!["sudo loginctl enable-linger 1000", "kr setup"],
        ),
        (
            "taking_back_failed",
            vec![
                "loginctl show-user 1000 --property=Linger",
                "loginctl disable-linger 1000",
            ],
        ),
    ] {
        let output = format!(
            r#"{{"ok":false,"code":"refused","message":"it did not work","exit_code":1,"end":"{end}"}}"#
        );
        let stand = Stand::new().holding("boot").enabling(Ran {
            ok: false,
            output: output.into_bytes(),
            errors: Vec::new(),
        });
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        assert_eq!(next_commands(&results), expected, "{end}");
    }
    // An agent whose status could not be read: its line and its command come from one place, so the
    // command that the line names is the one in the list.
    let stand = Stand::new().replying("kr skill install --agent claude-code --scope user", "{}");
    let results = execute(
        &world.with_everything(),
        &only(&[Step::Start, Step::Agents], false),
        &stand,
        &mut Record::default(),
    );
    let line = stand
        .said()
        .into_iter()
        .find(|line| line.starts_with("Claude Code: could not read"))
        .expect("the agent's own line");
    assert!(
        line.contains("`kr skill status --agent claude-code --scope user`"),
        "{line}"
    );
    assert!(has_command(
        &next_commands(&results),
        "kr skill status --agent claude-code --scope user"
    ));
}

#[test]
fn yes_and_a_session_stop_before_the_pairing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new();
    let results = execute(&host, &yes(), &stand, &mut Record::default());
    let pair = outcome(&results, Step::Pair);
    assert!(
        matches!(pair, Outcome::Pending(_)) && !pair.fails(),
        "{pair:?}"
    );
    assert!(
        pair.detail()
            .expect("a detail")
            .to_string()
            .contains("kr pair")
    );
    assert!(stand.attached().is_empty() && stand.asks() == 0);

    let mut host = world.with_everything();
    host.in_session = true;
    let stand = Stand::new();
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Pending(_)));
    assert!(stand.attached().is_empty() && stand.asks() == 0);
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("outside every session")),
        "{:?}",
        stand.said()
    );

    // A host that has a paired phone is done whatever way the run goes: the list is read before
    // the stops, and the closing does not tell the person to pair.
    let mut in_session = world.with_everything();
    in_session.in_session = true;
    for (name, host, plan) in [
        ("yes", world.with_everything(), yes()),
        ("a session", in_session, asking()),
    ] {
        let stand = Stand::new().holding("paired");
        let results = execute(&host, &plan, &stand, &mut Record::default());
        let pair = outcome(&results, Step::Pair);
        assert!(matches!(pair, Outcome::AlreadyDone), "{name}: {pair:?}");
        assert!(
            !has_command(&next_commands(&results), "kr pair"),
            "{name}: {:?}",
            next_commands(&results)
        );
        assert!(stand.attached().is_empty(), "{name}");
    }
}

#[test]
fn no_pairing_starts_under_yes_under_json_or_inside_a_session() {
    // `--yes` and `--json` ask nobody, and the stand-in holds no attached command: nothing that
    // issues an invitation ran.
    for json in [false, true] {
        let world = World::new();
        let stand = Stand::new();
        run_steps(&world.with_everything(), &yes(), &stand, json);
        assert!(
            stand.attached().is_empty(),
            "json {json}: {:?}",
            stand.attached()
        );
        assert_eq!(stand.asks(), 0, "json {json}");
    }
    // A run at the keyboard inside a session is asked once, at the opening, and issues nothing.
    let world = World::new();
    let mut host = world.with_everything();
    host.in_session = true;
    let stand = Stand::new();
    run_steps(&host, &asking(), &stand, false);
    assert!(stand.attached().is_empty(), "{:?}", stand.attached());
    assert_eq!(stand.asks(), 1, "only the opening asks");
}

/// The command that the closing's list gives for a run where the account step did not sign this
/// computer in and the sign-in can work next.
const SIGN_IN_COMMAND: &str = "kr account sign-in";

#[test]
fn the_account_step_comes_after_the_start_and_right_before_the_pairing() {
    let ids: Vec<&str> = Step::ALL.iter().map(|step| step.id()).collect();
    assert_eq!(ids.len(), 14);
    assert_eq!(ids[ids.len() - 2..], ["account", "pair"]);
    let place = |step: Step| ids.iter().position(|id| *id == step.id()).expect("a step");
    assert!(place(Step::Start) < place(Step::Account));
    assert_eq!(Step::from_id("account"), Some(Step::Account));
    // The start at login keeps its own name.
    assert_eq!(Step::from_id("login"), Some(Step::Login));
    // The step that makes each window a session is `terminals`, after the power step and before
    // the agents; the singular names no step.
    assert_eq!(Step::from_id("terminals"), Some(Step::Terminals));
    assert_eq!(Step::from_id("terminal"), None);
    assert_eq!(place(Step::Terminals), place(Step::Power) + 1);
    assert_eq!(place(Step::Agents), place(Step::Terminals) + 1);
}

#[test]
fn the_sign_in_starts_only_after_a_yes_from_a_person_who_can_answer() {
    let world = World::new();
    // `--yes` and `--json`: nobody is asked, and nothing starts.
    let stand = Stand::new();
    let results = execute(
        &world.with_everything(),
        &yes(),
        &stand,
        &mut Record::default(),
    );
    let account = outcome(&results, Step::Account);
    assert!(
        matches!(account, Outcome::Pending(_)) && !account.fails(),
        "{account:?}"
    );
    assert!(
        account
            .detail()
            .expect("a detail")
            .to_string()
            .contains("kr account sign-in")
    );
    assert!(!stand.sign_in_started());
    assert!(stand.asks() <= 1, "the sign-in waits for no Enter");
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("stop before the sign-in"))
    );
    // Inside a KalaReach session: the same, whatever the answer would be.
    let mut host = world.with_everything();
    host.in_session = true;
    let stand = Stand::new();
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(matches!(
        outcome(&results, Step::Account),
        Outcome::Pending(_)
    ));
    assert!(!stand.sign_in_started());
    assert!(stand.asks() <= 1, "the sign-in waits for no Enter");
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("outside every session"))
    );
    // A run at the keyboard starts the sign-in with no question, and the read that follows it
    // says done.
    let stand = Stand::new();
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert!(stand.sign_in_started());
    assert!(
        !stand.attached().contains(&Call::AccountSignIn),
        "the sign-in command reads nothing, so it is not attached to the terminal"
    );
}

#[test]
fn a_computer_that_is_signed_in_is_not_asked_and_starts_no_sign_in() {
    let world = World::new();
    for plan in [asking(), yes()] {
        let stand = Stand::new().holding("signed-in");
        let results = execute(
            &world.with_everything(),
            &plan,
            &stand,
            &mut Record::default(),
        );
        assert!(matches!(
            outcome(&results, Step::Account),
            Outcome::AlreadyDone
        ));
        assert!(stand.asks() <= 1, "the sign-in waits for no Enter");
        assert!(!stand.sign_in_started());
        assert_eq!(stand.account_reads(), 1);
        assert!(
            stand.said().iter().all(|line| !line.contains("signed in")),
            "a computer that is signed in already says nothing of it: {:?}",
            stand.said()
        );
    }
}

#[test]
fn a_signed_in_computer_without_the_relays_right_is_not_done_and_the_words_say_what_to_run() {
    let world = World::new();
    let words_of = |results: &[(Step, Outcome)]| {
        let account = outcome(results, Step::Account);
        assert!(
            matches!(account, Outcome::Blocked(_)) && !account.fails(),
            "{account:?}"
        );
        account.detail().expect("words").to_string()
    };
    // Before the question: signed in without the right is no 'already done', and nothing starts.
    let stand = Stand::new().account_says(vec![account_document("signed_in_without_the_right")]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let words = words_of(&results);
    // The restart comes first, and the sign-in after it.
    let restart = words.find("kr host restart").expect("the restart");
    let sign_in = words.find("kr account sign-in").expect("the sign-in");
    assert!(restart < sign_in, "{words}");
    assert!(!stand.sign_in_started());
    assert!(stand.asks() <= 1, "the sign-in waits for no Enter");
    // After the sign-in, on a host that was running before this run: a read that finds the account
    // and not the right is no 'done', and the host may have asked before its configuration named
    // the account service, so the restart comes first. (A host that this run started has the
    // words of the service's own answer: the case of the fewer rights holds that form.)
    let stand = Stand::new().holding("daemon").account_says(vec![
        account_document("signed_out"),
        account_document("signed_in_without_the_right"),
    ]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Start),
        Outcome::AlreadyDone
    ));
    let words = words_of(&results);
    assert!(
        stands_in_order(&words, &["kr host restart", "kr account sign-in"]),
        "{words}"
    );
    assert!(stand.sign_in_started());
    // The words of a host that signs in nowhere name the restart too: its configuration may have
    // changed after it started.
    let stand = Stand::new().account_says(vec![account_document("unavailable")]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let words = words_of(&results);
    assert!(words.contains("kr host restart"), "{words}");
}

/// What `kr host network --json` says of a host whose configuration names no relay, and of one
/// whose relay is another service.
const NO_RELAY: &str = include_str!("fixtures/network_show/no_relay.json");
const ANOTHER_RELAY: &str = include_str!("fixtures/network_show/another_relay.json");

/// The words of an account step that is not done yet and is no failure.
fn blocked_words(results: &[(Step, Outcome)]) -> String {
    let account = outcome(results, Step::Account);
    assert!(
        matches!(account, Outcome::Blocked(_)) && !account.fails(),
        "{account:?}"
    );
    account.detail().expect("words").to_string()
}

/// Where each word stands in `words`, in the order asked for: every word is there, and each stands
/// before the next.
fn stands_in_order(words: &str, order: &[&str]) -> bool {
    let places: Vec<Option<usize>> = order.iter().map(|word| words.find(word)).collect();
    places.iter().all(Option::is_some) && places.windows(2).all(|pair| pair[0] < pair[1])
}

/// The two reads that can find a computer signed in without the relay's right, each as the
/// answers the stand-in gives: the first read finds it (a sign-in of an earlier run), and the read
/// that follows the sign-in finds it (the sign-in of this run).
fn without_the_right_at(first: bool) -> Vec<Ran> {
    if first {
        vec![account_document("signed_in_without_the_right")]
    } else {
        vec![
            account_document("signed_out"),
            account_document("signed_in_without_the_right"),
        ]
    }
}

#[test]
fn the_service_granting_fewer_rights_is_said_only_after_this_runs_sign_in_on_a_host_this_run_started()
 {
    let world = World::new();
    // The sign-in is of an earlier run: the host may have asked before its configuration named the
    // account service, so it restarts and signs in again, and the words say what follows if that
    // was done already. The start of this run changes nothing of that.
    let stand = Stand::new().account_says(without_the_right_at(true));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Start), Outcome::Done));
    assert!(!stand.sign_in_started());
    let words = blocked_words(&results);
    assert!(
        stands_in_order(
            &words,
            &[
                "kr host restart",
                "kr account sign-in",
                "If that does not help",
                "`kr account show` says what was granted",
            ]
        ),
        "{words}"
    );
    assert!(!words.contains("granted fewer rights"), "{words}");
    // This run's sign-in, and a host that was running before this run: it asked with the
    // configuration of its own start, so the same words stand.
    let stand = Stand::new()
        .holding("daemon")
        .account_says(without_the_right_at(false));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Start),
        Outcome::AlreadyDone
    ));
    assert!(stand.sign_in_started());
    let words = blocked_words(&results);
    assert!(
        stands_in_order(
            &words,
            &[
                "kr host restart",
                "kr account sign-in",
                "If that does not help",
                "`kr account show` says what was granted",
            ]
        ),
        "{words}"
    );
    assert!(!words.contains("granted fewer rights"), "{words}");
    // This run's sign-in on a host that this run started: the host asked with the configuration as
    // it stands, the right is the service's to give, and a restart would change nothing.
    let stand = Stand::new().account_says(without_the_right_at(false));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Start), Outcome::Done));
    assert!(stand.sign_in_started());
    let words = blocked_words(&results);
    assert!(
        stands_in_order(
            &words,
            &[
                "this computer is signed in",
                "the service granted fewer rights than this host asked for",
                "`kr account show` says which it granted",
            ]
        ),
        "{words}"
    );
    assert!(!words.contains("kr host restart"), "{words}");
}

#[test]
fn a_host_whose_configuration_names_no_relay_is_sent_to_join_the_network_first() {
    let world = World::new();
    for first in [true, false] {
        let stand = Stand::new()
            .replying("kr host network", NO_RELAY)
            .account_says(without_the_right_at(first));
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        assert_eq!(stand.sign_in_started(), !first, "first read: {first}");
        let words = blocked_words(&results);
        assert!(
            stands_in_order(
                &words,
                &[
                    "this computer is signed in",
                    "names no relay",
                    "kr host network --join",
                    "kr host restart",
                    "kr account sign-in",
                ]
            ),
            "first read: {first}: {words}"
        );
    }
}

#[test]
fn a_host_whose_relay_is_another_service_needs_no_account_and_its_step_is_already_done() {
    let world = World::new();
    for first in [true, false] {
        let stand = Stand::new()
            .replying("kr host network", ANOTHER_RELAY)
            .account_says(without_the_right_at(first));
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        assert_eq!(stand.sign_in_started(), !first, "first read: {first}");
        // The step is already done, and explains nothing before it says so.
        assert!(
            stand
                .said()
                .iter()
                .all(|line| !line.contains("relay is another service")),
            "first read: {first}: {:?}",
            stand.said()
        );
        assert!(
            !has_command(&next_commands(&results), SIGN_IN_COMMAND),
            "first read: {first}"
        );
        assert!(
            matches!(outcome(&results, Step::Account), Outcome::AlreadyDone),
            "first read: {first}: {:?}",
            outcome(&results, Step::Account)
        );
    }
}

#[test]
fn a_network_configuration_that_cannot_be_read_still_says_that_the_computer_is_signed_in() {
    let world = World::new();
    for first in [true, false] {
        let stand = Stand::new()
            .unreadable("kr host network")
            .account_says(without_the_right_at(first));
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        assert_eq!(stand.sign_in_started(), !first, "first read: {first}");
        let words = blocked_words(&results);
        assert!(
            stands_in_order(
                &words,
                &[
                    "this computer is signed in",
                    "could not read the network configuration",
                    "kr host network",
                    "kr account show",
                ]
            ),
            "first read: {first}: {words}"
        );
        assert!(
            !words.contains("kr host restart"),
            "first read: {first}: {words}"
        );
    }
}

#[test]
fn an_unreadable_network_answer_is_no_relay_that_the_configuration_names() {
    let world = World::new();
    let stand = Stand::new()
        .replying("kr host network", r#"{"ok":true,"network":{}}"#)
        .account_says(without_the_right_at(true));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let words = blocked_words(&results);
    assert!(!words.contains("names no relay"), "{words}");
    assert!(
        words.contains("could not read the network configuration"),
        "{words}"
    );
}

#[test]
fn an_answer_of_the_account_command_that_cannot_be_read_is_never_a_sign_in_that_stands() {
    let said = |text: &str| Ran {
        ok: true,
        output: text.as_bytes().to_vec(),
        ..Ran::default()
    };
    let unreadable = [
        // The command failed: no daemon answers.
        Ran::default(),
        said(""),
        said("not a document"),
        said(r#"{"ok":true,"state":"from_a_newer_kr"}"#),
        said(r#"{"ok":false,"state":"signed_in"}"#),
    ];
    let world = World::new();
    for answer in &unreadable {
        // Before the question: the step could not read where the sign-in stands, so it says that
        // and names the status command, asks nothing and starts nothing.
        let stand = Stand::new().account_says(vec![answer.clone()]);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        let account = outcome(&results, Step::Account);
        assert!(
            matches!(account, Outcome::CouldNotRead(_)) && !account.fails(),
            "{account:?}"
        );
        let words = account.detail().expect("words").to_string();
        assert!(words.contains("kr account show"), "{words}");
        assert!(!stand.sign_in_started());
        assert_eq!(stand.account_reads(), 1);
        assert!(stand.asks() <= 1, "the sign-in waits for no Enter");
        // After the sign-in started: the read that follows it cannot read it, and it is never
        // done. A command that failed has no daemon behind it, which the host comes first for;
        // any other answer that is not the document is pending.
        let stand = Stand::new().account_says(vec![account_document("signed_out"), answer.clone()]);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        let account = outcome(&results, Step::Account);
        assert!(
            matches!(account, Outcome::Pending(_) | Outcome::Blocked(_)) && !account.fails(),
            "{account:?}"
        );
        assert!(!account.holds(), "{account:?}");
        assert_eq!(stand.account_reads(), 2);
    }
}

/// The calls of a run that the order of the account step and the pairing is read from, by short
/// name. A pause is a place where the run asks the person for a line.
fn account_order(stand: &Stand) -> Vec<&'static str> {
    stand
        .events
        .borrow()
        .iter()
        .filter_map(|event| match event {
            Event::Ran(Call::AccountShow) => Some("read"),
            Event::Ran(Call::AccountSignIn) => Some("sign-in"),
            Event::Asked(_) => Some("pause"),
            Event::Attached(Call::Pair) => Some("pair"),
            _ => None,
        })
        .collect()
}

#[test]
fn a_run_at_the_keyboard_reads_the_account_signs_in_reads_until_it_stands_and_then_pairs() {
    let world = World::new();
    let stand = Stand::new().account_says(vec![
        account_document("signed_out"),
        account_document("signed_in"),
    ]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    // No read follows the pairing, and nothing pauses for it.
    assert_eq!(account_order(&stand), ["read", "sign-in", "read", "pair"]);
    // The sign-in command runs with its input closed, and only the pairing is attached.
    assert_eq!(stand.attached(), [Call::Pair]);
    // The outcome is what the read that followed the sign-in said.
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Done));
}

#[test]
fn the_sign_in_is_read_again_where_a_sign_in_started_and_nowhere_else() {
    let world = World::new();
    let ending = || account_document("ended");
    let started = |stand: Stand, plan: Plan, name: &str| {
        let results = execute(
            &world.with_everything(),
            &plan,
            &stand,
            &mut Record::default(),
        );
        assert!(stand.sign_in_started(), "{name}");
        assert_eq!(
            stand.account_reads(),
            2,
            "{name}: one read before, one after"
        );
        assert_eq!(
            account_order(&stand)[..3],
            ["read", "sign-in", "read"],
            "{name}: the second read follows the sign-in at once: {:?}",
            account_order(&stand)
        );
        assert!(
            matches!(outcome(&results, Step::Account), Outcome::Pending(_)),
            "{name}: {:?}",
            outcome(&results, Step::Account)
        );
    };
    let says = |last: Ran| vec![account_document("signed_out"), last];
    // A skipped pairing: the run ends after the account step.
    started(
        Stand::new().account_says(says(ending())),
        skipping(&["pair"]),
        "pairing skipped",
    );
    // A pairing that failed: it comes after the reads, and adds none.
    started(
        Stand::new().account_says(says(ending())).failing("kr pair"),
        asking(),
        "pairing failed",
    );
    // A sign-in command that failed.
    started(
        Stand::new()
            .account_says(says(ending()))
            .failing("kr account sign-in"),
        asking(),
        "sign-in command failed",
    );
    // No read after the first where no sign-in started.
    let not_started = |stand: Stand, plan: Plan, host: Host, reads: usize, name: &str| {
        execute(&host, &plan, &stand, &mut Record::default());
        assert!(!stand.sign_in_started(), "{name}");
        assert_eq!(stand.account_reads(), reads, "{name}");
    };
    let host = || world.with_everything();
    not_started(Stand::new(), skipping(&["account"]), host(), 0, "skipped");
    not_started(Stand::new(), yes(), host(), 1, "--yes");
    not_started(
        Stand::new().holding("signed-in"),
        asking(),
        host(),
        1,
        "already done",
    );
    let mut in_session = host();
    in_session.in_session = true;
    not_started(Stand::new(), asking(), in_session, 1, "session");
    for (document, name) in [
        (account_document("unavailable"), "unavailable"),
        (account_document("signed_in_withheld"), "withheld"),
        (
            account_document("signed_in_without_the_right"),
            "no relay right",
        ),
        (Ran::default(), "no daemon"),
    ] {
        not_started(
            Stand::new().account_says(vec![document]),
            asking(),
            host(),
            1,
            name,
        );
    }
    // No identity and a start step that did not come to done in this run: the read would make the
    // identity, so nothing is read.
    not_started(
        Stand::new().with_identity(Environment::Absent),
        skipping(&["start"]),
        host(),
        0,
        "no identity",
    );
}

#[test]
fn the_wait_sentence_stands_after_the_sign_in_and_before_the_pairing_in_every_combination() {
    let world = World::new();
    for (desktop, remote) in [(true, false), (false, false), (true, true), (false, true)] {
        for (plan, pairing) in [(asking(), true), (skipping(&["pair"]), false)] {
            let stand = Stand::new();
            let mut host = linux(&world, desktop, false);
            host.machine.remote = remote;
            execute(&host, &plan, &stand, &mut Record::default());
            let events = stand.events.borrow();
            let started = events
                .iter()
                .position(|event| *event == Event::Ran(Call::AccountSignIn))
                .expect("the sign-in ran");
            // The command's own lines are held back: the person sees setup's sentence. The stand-in's
            // launcher answers that a page opened in every state, and the address is said exactly
            // where the person cannot see a page open (no display, or a remote shell). The forward
            // sentence is said once there too, and before the command runs.
            let seen = desktop && !remote;
            let forwards: Vec<usize> = events
                .iter()
                .enumerate()
                .filter(|(_, event)| {
                    matches!(event, Event::Said(line) if line.contains("forward the port"))
                })
                .map(|(place, _)| place)
                .collect();
            assert_eq!(
                forwards.len(),
                usize::from(!desktop || remote),
                "desktop {desktop}, remote {remote}"
            );
            assert!(
                forwards.iter().all(|place| *place < started),
                "desktop {desktop}, remote {remote}"
            );
            let addresses = events
                .iter()
                .filter(
                    |event| matches!(event, Event::Said(line) if line.ends_with(SIGN_IN_ADDRESS)),
                )
                .count();
            assert_eq!(
                addresses,
                usize::from(!seen),
                "desktop {desktop}, remote {remote}"
            );
            // The wait sentence is said once, after the command ran, and no come-back line is said
            // before the sign-in starts. Where a page opened for the person it names the page; where
            // the address was said it is the sentence that follows the address.
            let wait = if seen {
                SIGN_IN_SENTENCE
            } else {
                "Setup waits up to ten minutes."
            };
            let sentences: Vec<usize> = events
                .iter()
                .enumerate()
                .filter(|(_, event)| matches!(event, Event::Said(line) if line == wait))
                .map(|(place, _)| place)
                .collect();
            assert_eq!(sentences.len(), 1, "desktop {desktop}, remote {remote}");
            assert!(started < sentences[0], "desktop {desktop}, remote {remote}");
            assert!(
                !events.iter().any(|event| matches!(
                    event,
                    Event::Said(line) if line.contains("The sign-in finishes in the browser")
                )),
                "desktop {desktop}, remote {remote}"
            );
            // Nothing pauses for the person after the sentence, and the pairing starts after it.
            assert!(
                !events.iter().any(|event| matches!(event, Event::Asked(_))),
                "desktop {desktop}, remote {remote}"
            );
            let paired = events
                .iter()
                .position(|event| *event == Event::Attached(Call::Pair));
            assert_eq!(
                paired.is_some(),
                pairing,
                "desktop {desktop}, remote {remote}"
            );
            if let Some(paired) = paired {
                assert!(sentences[0] < paired, "desktop {desktop}, remote {remote}");
            }
        }
    }
}

#[test]
fn where_no_browser_could_open_setup_says_the_address_that_the_command_gives() {
    let world = World::new();
    let stand = Stand::new().without_a_browser().holding("daemon");
    execute(
        &linux(&world, false, false),
        &only(&[Step::Account], false),
        &stand,
        &mut Record::default(),
    );
    let said = stand.said();
    // The address comes first, and the one sentence after it; the page that opened is never named.
    let address = said
        .iter()
        .position(|line| line.ends_with(SIGN_IN_ADDRESS))
        .expect("the address");
    assert!(
        said[address].starts_with("Open this address in a browser"),
        "{said:?}"
    );
    assert_eq!(said[address + 1], "Setup waits up to ten minutes.");
    assert!(
        said.iter().all(|line| !line.contains("page that opened")),
        "{said:?}"
    );
}

#[test]
fn the_sign_in_names_the_case_of_no_display_only_there_and_says_the_listing_before_it_starts() {
    let world = World::new();
    // A desktop reached over a remote shell has the sentence too: its browser would open on the
    // screen of the computer, not where the person is.
    for (desktop, remote) in [(true, false), (false, false), (true, true), (false, true)] {
        let stand = Stand::new().holding("daemon");
        let mut host = linux(&world, desktop, false);
        host.machine.remote = remote;
        execute(
            &host,
            &only(&[Step::Account], false),
            &stand,
            &mut Record::default(),
        );
        let events = stand.events.borrow();
        assert!(
            stand.sign_in_started(),
            "the sign-in starts with no question"
        );
        for old in [
            "through the KalaReach relay",
            "serves a computer that is signed in",
            "or prints the address to open",
            "an email address and the code that the mail brings",
        ] {
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, Event::Said(line) if line.contains(old))),
                "{old} is no longer said"
            );
        }
        let listing = events
            .iter()
            .position(|event| matches!(event, Event::Said(line) if line == "Signing in also lists this computer in your account."))
            .expect("the account listing notice");
        let started = events
            .iter()
            .position(|event| *event == Event::Ran(Call::AccountSignIn))
            .expect("the sign-in ran");
        assert!(listing < started);
        let forward = events
            .iter()
            .any(|event| matches!(event, Event::Said(line) if line.contains("On a host with no display, forward the port")));
        assert_eq!(
            forward,
            !desktop || remote,
            "desktop: {desktop}, remote: {remote}"
        );
        // The launcher answers that a page opened in every state. The sign-in line gives the
        // address where the person cannot see a page open, and names the page where they can.
        let address = events
            .iter()
            .any(|event| matches!(event, Event::Said(line) if line.ends_with(SIGN_IN_ADDRESS)));
        let page = events
            .iter()
            .any(|event| matches!(event, Event::Said(line) if line == SIGN_IN_SENTENCE));
        assert_eq!(
            address,
            !desktop || remote,
            "desktop: {desktop}, remote: {remote}"
        );
        assert_eq!(
            page,
            desktop && !remote,
            "desktop: {desktop}, remote: {remote}"
        );
    }
}

/// What the closing words of a run hold of the account step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Closes {
    /// The sentence that names `kr account sign-in`: the sign-in can work as the next act.
    SignInSentence,
    /// The sentence that says where the sign-in stands is not known and names `kr account show`:
    /// the first read could not be read, so nothing was started.
    NotKnown,
    /// The step's own words, which name the first thing to put right: the sign-in fails until then.
    FirstFix,
    /// Nothing of the account step: it is done.
    Nothing,
}

/// One end of the account step as a run: its name, what its closing words hold, the plan, the
/// stand-in and the change to the host.
type AccountRun = (&'static str, Closes, Plan, Stand, fn(&Stand));

/// A stand-in as it stands.
fn as_it_is(_: &Stand) {}

/// A stand-in on which no start has made an identity.
fn with_no_identity(stand: &Stand) {
    *stand.identity.borrow_mut() = Environment::Absent;
}

/// The ends that the account step can come to, each as a run of every step.
fn account_runs() -> Vec<AccountRun> {
    let said = |text: &str| Ran {
        ok: true,
        output: text.as_bytes().to_vec(),
        ..Ran::default()
    };
    vec![
        // A step that the person skipped has no entry in the list.
        (
            "skipped",
            Closes::Nothing,
            skipping(&["account"]),
            Stand::new(),
            as_it_is,
        ),
        // Under `--yes` the step starts nothing, so it is not done yet.
        ("yes", Closes::SignInSentence, yes(), Stand::new(), as_it_is),
        (
            "unread",
            Closes::NotKnown,
            asking(),
            Stand::new().account_says(vec![said("not a document")]),
            as_it_is,
        ),
        // The states of the read that follows a sign-in that started, each as the wait ends on it
        // (a sign-in that stays open ends at its bound). The sign-in sentence closes the run only
        // where the sign-in is the next act.
        (
            "last-ended",
            Closes::SignInSentence,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("ended"),
            ]),
            as_it_is,
        ),
        (
            "last-signed-out",
            Closes::SignInSentence,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("signed_out"),
            ]),
            as_it_is,
        ),
        (
            "last-unread",
            Closes::NotKnown,
            asking(),
            Stand::new().account_says(vec![account_document("signed_out"), said("not a document")]),
            as_it_is,
        ),
        (
            "last-waiting",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("waiting_for_browser"),
            ]),
            as_it_is,
        ),
        (
            "last-finishing",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("finishing"),
            ]),
            as_it_is,
        ),
        (
            "last-no-daemon",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![account_document("signed_out"), Ran::default()]),
            as_it_is,
        ),
        // A sign-in command that failed, followed by a state of the read: that state's own words.
        // A sign-in that is open with no address is not waited for: its one way on is said where
        // the step runs, and the closing words are the sentence of a sign-in still to do.
        (
            "failed-command-then-waiting",
            Closes::SignInSentence,
            asking(),
            Stand::new()
                .failing("kr account sign-in")
                .account_says(vec![
                    account_document("signed_out"),
                    account_document("waiting_for_browser"),
                ]),
            as_it_is,
        ),
        (
            "failed-command-then-ended",
            Closes::SignInSentence,
            asking(),
            Stand::new()
                .failing("kr account sign-in")
                .account_says(vec![
                    account_document("signed_out"),
                    account_document("ended"),
                ]),
            as_it_is,
        ),
        (
            "failed-command-then-signed-in",
            Closes::Nothing,
            asking(),
            Stand::new()
                .failing("kr account sign-in")
                .account_says(vec![
                    account_document("signed_out"),
                    account_document("signed_in"),
                ]),
            as_it_is,
        ),
        // A sign-in that is waited for and then stands, and one that is waited for and then ends
        // with no account.
        (
            "waited-then-signed-in",
            Closes::Nothing,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("waiting_for_browser"),
                account_document("signed_in"),
            ]),
            as_it_is,
        ),
        (
            "waited-then-ended",
            Closes::SignInSentence,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("waiting_for_browser"),
                account_document("ended"),
            ]),
            as_it_is,
        ),
        // The first read gave no answer: the step says that it could not read, and the closing
        // words name `kr account show` first. The sign-in fails until the configuration is right,
        // or the relay's right is there: the closing words name that first.
        (
            "no-daemon",
            Closes::NotKnown,
            asking(),
            Stand::new().account_says(vec![Ran::default()]),
            as_it_is,
        ),
        (
            "unavailable",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![account_document("unavailable")]),
            as_it_is,
        ),
        (
            "withheld",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![account_document("signed_in_withheld")]),
            as_it_is,
        ),
        (
            "no-relay-right",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![account_document("signed_in_without_the_right")]),
            as_it_is,
        ),
        // Three of these ends, found at the read that follows the sign-in: the sign-in began, and
        // then the host is signed in without the relay's right, presents no account, or its
        // configuration lets it sign in nowhere.
        (
            "withheld-at-the-last-read",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("signed_in_withheld"),
            ]),
            as_it_is,
        ),
        (
            "no-relay-right-at-the-last-read",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("signed_in_without_the_right"),
            ]),
            as_it_is,
        ),
        (
            "unavailable-at-the-last-read",
            Closes::FirstFix,
            asking(),
            Stand::new().account_says(vec![
                account_document("signed_out"),
                account_document("unavailable"),
            ]),
            as_it_is,
        ),
        // No host has run on this account and the run does not start one: the start step is
        // skipped. A run that starts the host makes the identity before the sign-in step.
        (
            "no-identity",
            Closes::FirstFix,
            skipping(&["start"]),
            Stand::new(),
            with_no_identity,
        ),
        (
            "signed-in",
            Closes::Nothing,
            asking(),
            Stand::new(),
            as_it_is,
        ),
        (
            "already",
            Closes::Nothing,
            asking(),
            Stand::new().holding("signed-in"),
            as_it_is,
        ),
    ]
}

/// Set in the environment of the test program that the case below starts again to read what a run
/// of the steps prints. A program started in any other way finds it unset.
const CLOSING_OBSERVER: &str = "KR_SETUP_TEST_CLOSING_OBSERVER";

/// The name that the harness runs the observer of the closing words under.
const CLOSING_OBSERVER_TEST: &str = "the_closing_words_of_each_end_of_the_account_step";

/// The longest that the observer may take before the case that started it ends it.
const CLOSING_OBSERVER_BOUND: Duration = Duration::from_secs(120);

/// The closing words of a run go to the standard output of the process, which a case cannot read
/// from inside. The case below starts this program again as this test, which runs each run of
/// `account_runs` with the real steps and the stand-in, and says each run's name before it.
#[test]
#[ignore = "the observer of the closing words, started by the case that reads them"]
fn the_closing_words_of_each_end_of_the_account_step() {
    if std::env::var_os(CLOSING_OBSERVER).is_none() {
        return;
    }
    // The harness has written the start of its own line: the first name begins a line of its own.
    println!();
    for (name, _, plan, stand, edit) in account_runs() {
        let world = World::new();
        println!("== {name}");
        let host = world.with_everything();
        edit(&stand);
        let _completion = run_steps(&host, &plan, &stand, false);
    }
    println!("== end");
}

/// What the observer test named `observer` printed, line by line, for each run it names.
fn closing_words_of_each_run(observer: &str) -> BTreeMap<String, Vec<String>> {
    use std::process::{Command, Stdio};

    let world = World::new();
    let out = world.dir.path().join("observer.out");
    let err = world.dir.path().join("observer.err");
    // The observer has a home folder and a temporary folder inside this case's own folder, and no
    // other part of the environment of this program.
    let home = world.dir.path().join("observer-home");
    let temporary = world.dir.path().join("observer-tmp");
    for folder in [&home, &temporary] {
        fs::create_dir_all(folder).expect("a folder of the observer");
    }
    let mut child = Command::new(std::env::current_exe().expect("this test program has a path"))
        .args([
            "--exact",
            observer,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &temporary)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env(CLOSING_OBSERVER, "1")
        .current_dir(world.dir.path())
        .stdin(Stdio::null())
        .stdout(fs::File::create(&out).expect("an output file"))
        .stderr(fs::File::create(&err).expect("an error file"))
        .spawn()
        .expect("the observer starts");
    let deadline = Instant::now() + CLOSING_OBSERVER_BOUND;
    let status = loop {
        match child.try_wait().expect("the observer can be waited for") {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            None => {
                // This case's own child, not collected yet. A kill that fails is said, and the wait
                // for the child to be gone has a bound of its own.
                let killed = child.kill();
                let gone = (0..200).any(|_| {
                    let ended = matches!(child.try_wait(), Ok(Some(_)));
                    if !ended {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    ended
                });
                panic!(
                    "the observer did not end within its bound (kill: {killed:?}, gone: {gone})"
                );
            }
        }
    };
    let printed = fs::read_to_string(&out).unwrap_or_default();
    let refused = fs::read_to_string(&err).unwrap_or_default();
    assert!(status.success(), "the observer failed: {printed}{refused}");
    assert!(printed.contains("1 passed"), "the observer ran: {printed}");
    let mut runs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in printed.lines() {
        if let Some(name) = line.strip_prefix("== ") {
            current = Some(name.to_owned());
            runs.entry(name.to_owned()).or_default();
        } else if let Some(name) = &current {
            runs.entry(name.clone()).or_default().push(line.to_owned());
        }
    }
    runs
}

#[test]
fn an_unfinished_account_step_adds_its_next_command_once_to_the_closing_list() {
    // The closing's list is made from the commands that the outcomes carry, in the steps' order,
    // each once, and from nothing else: every command that the account step's own outcome carries
    // stands in the list once, and the step's own words stay on its own line.
    let world = World::new();
    let mut own_words: BTreeMap<&str, String> = BTreeMap::new();
    let mut step_lines: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut lists: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (name, closes, plan, stand, edit) in account_runs() {
        let host = world.with_everything();
        edit(&stand);
        let results = execute(&host, &plan, &stand, &mut Record::default());
        step_lines.insert(name, stand.said());
        let next = next_commands(&results);
        let once = |command: &str| next.iter().filter(|one| **one == command).count();
        let account = outcome(&results, Step::Account);
        if account.unfinished() {
            for command in account.words().map_or(&[][..], |words| words.next()) {
                assert_eq!(once(&command.to_string()), 1, "{name}: {next:?}");
            }
        }
        match closes {
            Closes::SignInSentence => {
                assert_eq!(once(SIGN_IN_COMMAND), 1, "{name}: {next:?}");
            }
            Closes::NotKnown => {
                assert_eq!(once("kr account show"), 1, "{name}: {next:?}");
                assert!(
                    matches!(account, Outcome::CouldNotRead(_) | Outcome::Pending(_)),
                    "{name}: {account:?}"
                );
            }
            Closes::Nothing => {
                assert_eq!(once(SIGN_IN_COMMAND), 0, "{name}: {next:?}");
                assert_eq!(once("kr account show"), 0, "{name}: {next:?}");
            }
            Closes::FirstFix => {
                assert!(
                    matches!(account, Outcome::Blocked(_)),
                    "{name}: {account:?}"
                );
                // The host that does not run shares one entry with every step that waits for it;
                // any other first fix carries the commands of its own words.
                let waits_for_the_host = once("kr host restart") == 1 && once("kr setup") == 1;
                assert!(
                    waits_for_the_host || once("kr account show") == 1,
                    "{name}: {next:?}"
                );
                own_words.insert(name, account.detail().expect("words").to_string());
            }
        }
        lists.insert(name, next);
    }
    // The call that says it: the closing words that `run_steps` prints for each end of the step.
    let printed = closing_words_of_each_run(CLOSING_OBSERVER_TEST);
    for (name, closes, _, _, _) in account_runs() {
        let words = printed
            .get(name)
            .unwrap_or_else(|| panic!("the observer ran {name}: {printed:?}"));
        // The closing's list stands after its heading, one command to a line.
        let heading = words.iter().position(|line| line == "Not done yet. Run:");
        let listed = |text: &str| {
            heading.map_or(0, |at| {
                words[at + 1..].iter().filter(|line| *line == text).count()
            })
        };
        // The step's own words stand on its own line, once, and never in the closing.
        let on_its_own_line = |text: &str| {
            step_lines[name]
                .iter()
                .filter(|line| line.ends_with(text) && line.starts_with(Step::Account.title()))
                .count()
        };
        // The no-address sentence is the step's detail only: it stands once on the step's own line,
        // and the closing does not hold it. A line that says it again may begin it with a capital
        // letter, so the count reads every line in lower case.
        if name == "failed-command-then-waiting" {
            let sentence = "a sign-in is open, but setup has no address for it";
            let on_step_lines = step_lines[name]
                .iter()
                .filter(|line| line.to_lowercase().contains(sentence))
                .count();
            assert_eq!(on_step_lines, 1, "{name}: {:?}", step_lines[name]);
            assert!(
                words
                    .iter()
                    .all(|line| !line.to_lowercase().contains(sentence)),
                "{name}: {words:?}"
            );
        }
        // The printed list is the list of the outcomes' own commands, line for line.
        let expected = &lists[name];
        match heading {
            Some(at) => assert_eq!(&words[at + 1..], expected.as_slice(), "{name}: {words:?}"),
            None => assert!(expected.is_empty(), "{name}: {words:?}"),
        }
        match closes {
            Closes::SignInSentence => {
                assert_eq!(
                    listed(SIGN_IN_COMMAND),
                    1,
                    "{name} lists it once: {words:?}"
                );
            }
            Closes::NotKnown => {
                assert_eq!(
                    listed("kr account show"),
                    1,
                    "{name} lists that it is not known, once: {words:?}"
                );
            }
            Closes::Nothing => {
                assert_eq!(listed(SIGN_IN_COMMAND), 0, "{name}: {words:?}");
            }
            Closes::FirstFix => {
                let own = &own_words[name];
                assert_eq!(
                    on_its_own_line(own),
                    1,
                    "{name} says its own words on its own line: {words:?}"
                );
                assert_eq!(
                    words.iter().filter(|line| *line == own).count(),
                    0,
                    "{name} does not repeat them in the closing: {words:?}"
                );
            }
        }
    }
}

/// One row of the closing table: what happened, the host, the steps that ran, the stand-in, and the
/// exact list, in the order of the words of each outcome's own line.
type ClosingRow = (&'static str, Host, Plan, Stand, Vec<&'static str>);

/// The name that the harness runs the observer of the closing table under.
const CLOSING_TABLE_OBSERVER_TEST: &str = "the_closing_words_of_each_row_of_the_closing_table";

/// Runs each row of the closing table with the real steps and says its closing words, as
/// `the_closing_words_of_each_end_of_the_account_step` does for the account step's runs.
#[test]
#[ignore = "the observer of the closing words, started by the case that reads them"]
fn the_closing_words_of_each_row_of_the_closing_table() {
    if std::env::var_os(CLOSING_OBSERVER).is_none() {
        return;
    }
    println!();
    let world = World::new();
    for (name, host, plan, stand, _) in closing_rows(&world) {
        // Each row starts with no record of the one before it.
        let _ = fs::remove_file(world.state().join("setup.json"));
        println!("== {name}");
        let _completion = run_steps(&host, &plan, &stand, false);
    }
    println!("== end");
}

/// The rows of the closing table, in `world`. The list is bounded: it is compared whole, and the run
/// is finite.
fn closing_rows(world: &World) -> Vec<ClosingRow> {
    let said = |text: &str| Ran {
        ok: true,
        output: text.as_bytes().to_vec(),
        ..Ran::default()
    };
    let claude = "kr skill install --agent claude-code --scope user";
    let codex = "kr skill install --agent codex --scope user";
    let mut rows: Vec<ClosingRow> = vec![
        (
            "the account's read has no answer: the restart comes first",
            world.with_everything(),
            only(&[Step::Start, Step::Account], false),
            Stand::new().account_says(vec![account_document("signed_out"), Ran::default()]),
            vec!["kr host restart", "kr account show"],
        ),
        (
            "no relay is named: the join, the restart, then the sign-in",
            world.with_everything(),
            only(&[Step::Start, Step::Account], false),
            Stand::new()
                .replying("kr host network", NO_RELAY)
                .account_says(without_the_right_at(true)),
            vec![
                "kr host network --join",
                "kr host restart",
                "kr account sign-in",
            ],
        ),
        (
            "the account lacks the relay's right: the restart, the sign-in, the status",
            world.with_everything(),
            only(&[Step::Start, Step::Account], false),
            Stand::new().account_says(without_the_right_at(true)),
            vec!["kr host restart", "kr account sign-in", "kr account show"],
        ),
        (
            "the sign-in's state is not readable: the status command, not the action",
            world.with_everything(),
            only(&[Step::Start, Step::Account], false),
            Stand::new().account_says(vec![account_document("signed_out"), said("not a document")]),
            vec!["kr account show"],
        ),
        (
            "the boot start with keys not chosen waits for the host",
            linux(world, false, false),
            only(&[Step::Start, Step::Boot, Step::Linger], false),
            Stand::new().holding("keys-not_chosen"),
            vec!["kr host restart", "kr setup"],
        ),
        (
            "two agents that could not be read: both status commands",
            world.with_everything(),
            only(&[Step::Start, Step::Agents], false),
            Stand::new().replying(claude, "{}").replying(codex, "{}"),
            vec![
                "kr skill status --agent claude-code --scope user",
                "kr skill status --agent codex --scope user",
            ],
        ),
        (
            "a failed action that is not the pairing: its own command",
            world.with_everything(),
            only(&[Step::Shell], false),
            Stand::new().failing("kr shell install"),
            vec!["kr shell install"],
        ),
        (
            "an unread pairing list: its status command and no pairing",
            world.with_everything(),
            only(&[Step::Start, Step::Pair], false),
            Stand::new().unreadable("kr device list"),
            vec!["kr device list"],
        ),
        (
            "a run whose only unfinished steps are the account and the pairing",
            world.with_everything(),
            only(&[Step::Start, Step::Account, Step::Pair], true),
            Stand::new(),
            vec!["kr account sign-in", "kr pair"],
        ),
        (
            "only the account and the pairing wait for the host: one entry for both",
            world.with_everything(),
            only(&[Step::Account, Step::Pair], false),
            Stand::new().with_identity(Environment::Absent),
            vec!["kr host restart", "kr setup"],
        ),
    ];
    // A startup file that holds another block of the search path: the words say to run setup
    // again, and the list holds that command.
    let another_block = world.with_everything();
    fs::write(
        world.zshrc(),
        format!("{ORIGINAL}{}\necho hello\n{}\n", path::BEGIN, path::END),
    )
    .expect("a profile");
    rows.push((
        "another block in a startup file: the setup again",
        another_block,
        only(&[Step::Path], false),
        Stand::new(),
        vec!["kr setup"],
    ));
    // A startup file that is over the size that setup reads: the same command.
    let mut bash = world.with_everything();
    bash.shell = Some("bash".to_owned());
    let full = world.home().join(".bash_profile");
    let size = usize::try_from(path::READ_LIMIT).expect("a size") - 1;
    fs::write(&full, vec![b'#'; size]).expect("a file");
    rows.push((
        "a startup file over the size that setup reads: the setup again",
        bash,
        only(&[Step::Path], false),
        Stand::new(),
        vec!["kr setup"],
    ));
    rows
}

#[test]
fn the_closing_list_is_what_the_outcomes_carry_in_each_combination_that_a_second_logic_got_wrong() {
    let world = World::new();
    let printed = closing_words_of_each_run(CLOSING_TABLE_OBSERVER_TEST);
    for (name, host, plan, stand, expected) in closing_rows(&world) {
        let results = execute(&host, &plan, &stand, &mut Record::default());
        assert_eq!(next_commands(&results), expected, "{name}: {results:?}");
        // Whatever the list holds, a step is unfinished, and no step ended as ready.
        assert!(
            results.iter().any(|(_, outcome)| outcome.unfinished()),
            "{name}: {results:?}"
        );
        // Every unfinished step carries a command, so the closing has a line for it.
        for (step, found) in &results {
            assert!(
                !found.unfinished() || found.words().is_some_and(|words| !words.next().is_empty()),
                "{name}: {step:?}: {found:?}"
            );
        }
        // The printed closing is the heading and the list, line for line, and never the ready line.
        let words = printed
            .get(name)
            .unwrap_or_else(|| panic!("the observer ran {name}: {printed:?}"));
        let heading = words
            .iter()
            .position(|line| line == "Not done yet. Run:")
            .unwrap_or_else(|| panic!("{name}: {words:?}"));
        assert_eq!(
            &words[heading + 1..],
            expected.as_slice(),
            "{name}: {words:?}"
        );
        assert!(
            words.iter().all(|line| !line.contains("is ready")),
            "{name}: {words:?}"
        );
    }
}

/// What a person is told of the phone where no account stands after the read: the sentence is true
/// for every configuration of the host.
const WITHOUT_AN_ACCOUNT: &str = "Without an account your phone reaches this computer only over a direct connection, when both are on the same network";

#[test]
fn the_sentence_on_the_phone_without_an_account_stands_only_where_the_sign_in_ended_with_no_account()
 {
    let world = World::new();
    let ended = [
        "last-ended",
        "last-signed-out",
        "failed-command-then-ended",
        "waited-then-ended",
    ];
    for (name, _, plan, stand, edit) in account_runs() {
        let host = world.with_everything();
        edit(&stand);
        let results = execute(&host, &plan, &stand, &mut Record::default());
        let words = outcome(&results, Step::Account)
            .detail()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            !words.contains("home network") && !words.contains("relay_only"),
            "{name}: {words}"
        );
        assert_eq!(
            words.contains(WITHOUT_AN_ACCOUNT),
            ended.contains(&name),
            "{name}: {words}"
        );
    }
}

#[test]
fn the_daemon_starts_before_the_questions_about_start_at_login() {
    let place = |step: Step| {
        Step::ALL
            .iter()
            .position(|one| *one == step)
            .expect("a step")
    };
    assert!(place(Step::Start) < place(Step::Login));
    assert!(place(Step::Startup) < place(Step::Start));
    assert!(place(Step::Login) < place(Step::Pair));
}

#[test]
fn the_daily_read_is_explained_before_any_step_runs() {
    let world = World::new();
    let all: Vec<&str> = Step::ALL.iter().map(|step| step.id()).collect();
    let mut host = world.with_everything();
    host.telling = Some(telling());
    for plan in [yes(), skipping(&all)] {
        let stand = Stand::new();
        execute(&host, &plan, &stand, &mut Record::default());
        let events = stand.events.borrow();
        let words = |needle: &str| {
            events
                .iter()
                .position(|event| matches!(event, Event::Said(line) if line.contains(needle)))
                .unwrap_or_else(|| panic!("{needle} is never said"))
        };
        let address = words("tells the site where the read comes from");
        let stop = words("updates.check");
        assert!(words("KR_NO_UPDATE_CHECK=1") == stop);
        // The words open the run: no command runs, no question is asked and no line of any step is
        // said before them.
        assert_eq!(address, 0, "nothing runs, asks or is said before the words");
        assert!(address < stop);
    }
    host.root = true;
    let stand = Stand::new();
    execute(&host, &yes(), &stand, &mut Record::default());
    assert!(
        stand
            .said()
            .iter()
            .all(|line| !line.contains("updates.check")),
        "a refused run says nothing of the read"
    );
}

/// What the notice says of the daily read, as far as these cases need: setup says what the host
/// holds, and the notice is the one source of it.
fn telling() -> Vec<Shown> {
    vec![
        Shown::said(
            "Once a day kr reads one small file, and tells the site where the read comes from.",
        ),
        Shown::said(
            "To stop it, set updates.check to off, or set KR_NO_UPDATE_CHECK=1 in the environment.",
        ),
    ]
}

#[test]
fn the_mark_of_the_daily_read_goes_down_only_where_the_words_were_said_and_a_step_ran() {
    let all: Vec<&str> = Step::ALL.iter().map(|step| step.id()).collect();
    let marked = |host: &Host| {
        std::fs::read_dir(&host.state_root).is_ok_and(|mut entries| entries.next().is_some())
    };
    // Every step skipped: the words were said, nothing ran, and setup wrote nothing.
    let world = World::new();
    let mut host = world.with_everything();
    host.telling = Some(telling());
    execute(
        &host,
        &skipping(&all),
        &Stand::new(),
        &mut Record::default(),
    );
    assert!(!marked(&host), "nothing ran, so no mark");
    // A step ran: the words were said once, and the mark stands.
    let ran = Stand::new();
    execute(&host, &yes(), &ran, &mut Record::default());
    assert!(
        marked(&host),
        "the person was told and a step ran, so the mark stands: {:?}",
        ran.said()
            .iter()
            .filter(|line| line.contains("could not record"))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        ran.said()
            .iter()
            .filter(|line| line.contains("updates.check"))
            .count(),
        1,
        "the words are said once"
    );
    // A build that holds no address of the pointer says nothing and marks nothing.
    let other = World::new();
    let plain = other.with_everything();
    let stand = Stand::new();
    execute(&plain, &yes(), &stand, &mut Record::default());
    assert!(!marked(&plain), "no words, so no mark");
    assert!(
        stand
            .said()
            .iter()
            .all(|line| !line.contains("updates.check")),
        "a build without the address says nothing of the read"
    );
}

#[test]
fn the_daily_read_notice_stands_directly_above_the_prompt_and_is_said_once() {
    let world = World::new();
    let mut host = world.with_everything();
    host.telling = Some(telling());
    let stand = Stand::new();
    let _completion = run_steps(&host, &asking(), &stand, false);
    let events = stand.events.borrow();
    let notice: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| matches!(event, Event::Said(line) if line.contains("updates.check")))
        .map(|(place, _)| place)
        .collect();
    assert_eq!(notice.len(), 1, "the words are said once");
    let prompt = events
        .iter()
        .position(|event| matches!(event, Event::Asked(_)))
        .expect("the prompt");
    assert_eq!(
        notice[0] + 1,
        prompt,
        "the notice is the last thing before the prompt: {events:?}"
    );
}

#[test]
fn the_record_stands_before_the_sign_in_starts() {
    let world = World::new();
    let stand = Stand::new().watching_the_record_in(world.state());
    let _completion = run_steps(&world.with_everything(), &asking(), &stand, false);
    let held = stand
        .record_at_sign_in()
        .expect("the sign-in started")
        .expect("a record stood when the sign-in started");
    assert!(
        held.contains(r#""shell":"done""#),
        "a stop in the wait leaves what the steps before it did: {held}"
    );
    assert!(
        !held.contains(r#""account""#),
        "the record before the sign-in does not hold the sign-in: {held}"
    );
    let end = fs::read_to_string(world.state().join("setup.json")).expect("the record at the end");
    assert!(
        end.contains(r#""account":"done""#),
        "the record at the end holds the sign-in: {end}"
    );
}

#[test]
fn the_writer_adds_the_block_once() {
    let world = World::new();
    fs::write(world.zshrc(), ORIGINAL).expect("a profile");
    let profile = zshrc_profile(&world);
    let directory = Path::new("/opt/kr/bin");
    let first = add_block(&profile, &world.home(), directory).expect("added");
    assert_eq!(first, Added::Written);
    let once = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(count(&once, path::BEGIN), 1, "{once}");
    let again = add_block(&profile, &world.home(), directory).expect("added again");
    assert_eq!(again, Added::Already, "a second write finds the block");
    assert_eq!(
        fs::read_to_string(world.zshrc()).expect("the profile"),
        once,
        "a second write changes nothing"
    );
}

/// A run of every step on the stand-in, where the person says yes to the default of each question.
fn run_yes(host: &Host, stand: &Stand) -> Vec<(Step, Outcome)> {
    execute(host, &yes(), stand, &mut Record::default())
}

#[test]
fn a_dangling_link_at_the_profile_is_refused() {
    let world = World::new();
    let outside = world.outside().join("missing-zshrc");
    symlink(&outside, world.zshrc()).expect("a link");
    let results = run_yes(&world.with_everything(), &Stand::new());
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Failed(_)),
        "{:?}",
        outcome(&results, Step::Path)
    );
    assert!(!outside.exists(), "nothing is made at the end of the link");
    // The same where the link's target would stand inside the home folder.
    let inside = world.home().join("missing-inside");
    fs::remove_file(world.zshrc()).expect("the case's own link");
    symlink(&inside, world.zshrc()).expect("a link");
    let results = run_yes(&world.with_everything(), &Stand::new());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    assert!(!inside.exists(), "nothing is made at the end of the link");
}

#[test]
fn bash_on_a_mac_writes_the_login_file_that_is_there() {
    let world = World::new();
    let profile = world.home().join(".profile");
    fs::write(&profile, ORIGINAL).expect("a profile");
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    host.macos = true;
    let results = run_yes(&host, &Stand::new());
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Done),
        "{:?}",
        outcome(&results, Step::Path)
    );
    let text = fs::read_to_string(&profile).expect("the profile");
    assert_eq!(count(&text, path::BEGIN), 1, "{text}");
    assert!(
        !world.home().join(".bash_profile").exists(),
        "a new .bash_profile would stop bash from reading .profile"
    );
    assert!(!world.home().join(".bashrc").exists());
}

#[test]
fn bash_on_linux_writes_the_block_where_both_kinds_of_shell_read() {
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    let results = run_yes(&host, &Stand::new());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Done));
    for name in [".bashrc", ".bash_profile"] {
        let text = fs::read_to_string(world.home().join(name)).expect("a profile");
        assert_eq!(count(&text, path::BEGIN), 1, "{name}: {text}");
    }
    let again = run_yes(&host, &Stand::new());
    assert!(matches!(outcome(&again, Step::Path), Outcome::AlreadyDone));
}

/// The words of the path step, where the shell reads no startup file that setup writes; nothing is
/// written in the home folder.
fn by_hand_words(shell: Option<&str>) -> (String, PathBuf) {
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = shell.map(str::to_owned);
    let stand = Stand::new();
    let results = run_yes(&host, &stand);
    let path_step = outcome(&results, Step::Path);
    // Setup can never see this fix: it is no unfinished step, so the closing names no command for
    // it and takes no ready line away.
    assert!(
        matches!(path_step, Outcome::ByHand(_)) && !path_step.fails() && !path_step.unfinished(),
        "{shell:?}: {path_step:?}"
    );
    assert_eq!(path_step.word(), "by hand", "{shell:?}");
    let said = stand.said().join("\n");
    assert!(
        said.contains("reads no startup file that setup writes"),
        "{shell:?}: {said}"
    );
    assert!(
        said.contains(&format!("{}: by hand: ", Step::Path.title())),
        "{shell:?}: {said}"
    );
    assert!(
        fs::read_dir(world.home()).expect("home").next().is_none(),
        "{shell:?}: no file is written"
    );
    let Outcome::ByHand(words) = path_step else {
        panic!("{path_step:?}");
    };
    (words.said(), host.kr_directory)
}

#[test]
fn a_shell_of_the_sh_family_that_reads_no_profile_is_given_the_line_to_add() {
    for shell in ["sh", "dash", "ksh"] {
        let (words, directory) = by_hand_words(Some(shell));
        let line = format!("export PATH=\"{}:$PATH\"", directory.display());
        assert!(words.contains(&line), "{shell}: {words}");
    }
}

#[test]
fn a_shell_with_no_known_line_is_given_the_folder_alone() {
    // The `export` line is wrong in the language of each of these.
    for shell in [Some("tcsh"), Some("csh"), Some("nu"), Some("xonsh"), None] {
        let (words, directory) = by_hand_words(shell);
        assert!(
            words.contains(&directory.display().to_string()),
            "{shell:?}: {words}"
        );
        assert!(!words.contains("export"), "{shell:?}: {words}");
        assert!(words.contains("knows no line"), "{shell:?}: {words}");
    }
}

#[test]
fn a_startup_file_that_another_run_holds_is_not_written() {
    let world = World::new();
    fs::write(world.zshrc(), ORIGINAL).expect("a profile");
    // The case holds the lock on its own copy of the open file, as another run of setup would.
    let held = fs::OpenOptions::new()
        .read(true)
        .append(true)
        .open(world.zshrc())
        .expect("the case's own handle");
    held.lock().expect("the lock is taken");
    let profile = zshrc_profile(&world);
    let result = add_block(&profile, &world.home(), Path::new("/opt/kr/bin"));
    assert!(
        result.is_err(),
        "a file that another run holds is not written"
    );
    assert_eq!(
        fs::read_to_string(world.zshrc()).expect("the profile"),
        ORIGINAL,
        "the file is as it was"
    );
    let words = result
        .err()
        .map(|words| words.to_string())
        .unwrap_or_default();
    assert!(words.contains("in use by another run of setup"), "{words}");
    held.unlock().expect("the lock is let go");
    // With the lock let go the same write goes through.
    let again = add_block(&profile, &world.home(), Path::new("/opt/kr/bin"));
    assert_eq!(again.ok(), Some(Added::Written));
}

#[test]
fn a_file_that_is_not_a_small_regular_file_is_refused() {
    let world = World::new();
    let host = world.with_everything();
    fs::create_dir(world.zshrc()).expect("a folder");
    let results = run_yes(&host, &Stand::new());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    fs::remove_dir(world.zshrc()).expect("the case's own folder");
    let big = vec![b'#'; usize::try_from(path::READ_LIMIT).expect("a size") + 1];
    fs::write(world.zshrc(), &big).expect("a big profile");
    let results = run_yes(&host, &Stand::new());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    assert_eq!(
        fs::read(world.zshrc()).expect("the profile"),
        big,
        "left as it was"
    );
}

#[test]
fn a_path_failure_that_a_second_run_can_cure_names_the_run_in_its_words_and_one_that_it_cannot_does_not()
 {
    let sentence = "Then run `kr setup` again.";
    for (name, profile) in [
        (
            "a lone mark",
            format!("{ORIGINAL}{}\nexport KEEP=1\n", path::BEGIN),
        ),
        (
            "another block",
            format!("{ORIGINAL}{}\necho hello\n{}\n", path::BEGIN, path::END),
        ),
    ] {
        let world = World::new();
        fs::write(world.zshrc(), profile).expect("a profile");
        let results = execute(
            &world.with_everything(),
            &only(&[Step::Path], false),
            &Stand::new(),
            &mut Record::default(),
        );
        let found = outcome(&results, Step::Path);
        assert!(found.unfinished(), "{name}: {found:?}");
        let words = found.words().expect("words").said();
        assert!(words.ends_with(sentence), "{name}: {words}");
        assert_eq!(words.matches(sentence).count(), 1, "{name}: {words}");
        assert_eq!(next_commands(&results), ["kr setup"], "{name}");
    }
    let world = World::new();
    let mut host = world.with_everything();
    host.kr_directory = PathBuf::from("/opt/kr:bin");
    let results = execute(
        &host,
        &only(&[Step::Path], false),
        &Stand::new(),
        &mut Record::default(),
    );
    let found = outcome(&results, Step::Path);
    assert!(
        matches!(found, Outcome::ByHand(_)) && !found.unfinished() && !found.fails(),
        "{found:?}"
    );
    let words = found.words().expect("words").said();
    assert!(!words.contains("kr setup"), "{words}");
    assert!(next_commands(&results).is_empty(), "{results:?}");
}

#[test]
fn a_startup_file_that_holds_another_blocks_marks_beside_a_folder_that_a_line_cannot_hold_ends_by_hand()
 {
    let world = World::new();
    let profile = format!("{ORIGINAL}{}\necho hello\n{}\n", path::BEGIN, path::END);
    fs::write(world.zshrc(), &profile).expect("a profile");
    let mut host = world.with_everything();
    host.kr_directory = PathBuf::from("/opt/kr:bin");
    let stand = Stand::new();
    let results = execute(
        &host,
        &only(&[Step::Path], false),
        &stand,
        &mut Record::default(),
    );
    let found = outcome(&results, Step::Path);
    assert!(
        matches!(found, Outcome::ByHand(_)) && !found.unfinished() && !found.fails(),
        "{found:?}"
    );
    assert_eq!(found.word(), "by hand");
    let words = found.words().expect("words").said();
    assert!(!words.contains("kr setup"), "{words}");
    assert!(next_commands(&results).is_empty(), "{results:?}");
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.starts_with("to do it yourself, put ")),
        "{:?}",
        stand.said()
    );
    assert_eq!(
        fs::read_to_string(world.zshrc()).expect("the profile"),
        profile,
        "the file is as it was"
    );
}

#[test]
fn a_lone_begin_mark_gets_no_second_block() {
    let world = World::new();
    let lone = format!("{ORIGINAL}{}\nexport KEEP=1\n", path::BEGIN);
    fs::write(world.zshrc(), &lone).expect("a profile");
    let results = run_yes(&world.with_everything(), &Stand::new());
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Failed(_)),
        "{:?}",
        outcome(&results, Step::Path)
    );
    assert_eq!(
        fs::read_to_string(world.zshrc()).expect("the profile"),
        lone,
        "a file with one mark alone is not written"
    );
}

#[test]
fn a_link_at_the_records_temporary_name_is_not_followed() {
    let world = World::new();
    let victim = world.outside().join("victim");
    fs::write(&victim, "keep me\n").expect("a file");
    symlink(&victim, world.state().join("setup.json.partial")).expect("a link");
    let mut record = Record::default();
    record.note(Step::Shell, &Outcome::Done);
    record.write(&world.state()).expect("the record is written");
    assert_eq!(
        fs::read_to_string(&victim).expect("the file"),
        "keep me\n",
        "the target of a link at a temporary name is kept"
    );
    assert_eq!(found(&world), record);
}

#[test]
fn the_state_folder_is_checked_before_the_record_is_written() {
    let world = World::new();
    let mut record = Record::default();
    record.note(Step::Shell, &Outcome::Done);
    // A folder that group and others can use is tightened, and setup says so.
    fs::set_permissions(world.state(), fs::Permissions::from_mode(0o755)).expect("a mode");
    let note = record.write(&world.state()).expect("written");
    assert!(note.is_some(), "setup says that it tightened the folder");
    let mode = fs::metadata(world.state()).expect("metadata").mode();
    assert_eq!(mode & 0o077, 0, "the folder is owner only: {mode:o}");
    // A link in its place is refused.
    let linked = world.dir.path().join("linked");
    symlink(world.outside(), &linked).expect("a link");
    assert!(record.write(&linked).is_err());
    assert!(
        fs::read_dir(world.outside())
            .expect("outside")
            .next()
            .is_none(),
        "nothing is written through the link"
    );
    // The same link named with a separator at its end is a link as well.
    let with_separator = PathBuf::from(format!("{}/", linked.display()));
    let refused = record
        .write(&with_separator)
        .expect_err("a link that ends in a separator is refused");
    assert!(refused.to_string().contains("link"), "{refused}");
    assert!(
        fs::read_dir(world.outside())
            .expect("outside")
            .next()
            .is_none(),
        "nothing is written through the link with a separator"
    );
}

#[test]
fn a_record_that_cannot_be_used_is_said_and_one_from_a_newer_kr_is_kept() {
    let world = World::new();
    let file = world.state().join("setup.json");
    let newer = r#"{"version":2,"steps":{"shell":"done"},"future":true}"#;
    fs::write(&file, newer).expect("a record");
    assert!(matches!(Record::read(&world.state()), Loaded::Newer(2)));
    for damaged in ["not json", r#"{"steps":{}}"#, r#"{"version":1,"steps":7}"#] {
        fs::write(&file, damaged).expect("a record");
        assert!(
            matches!(Record::read(&world.state()), Loaded::Damaged(_)),
            "{damaged}"
        );
    }
    // A link at the record's name is not followed.
    fs::remove_file(&file).expect("the case's own file");
    let victim = world.outside().join("record");
    fs::write(&victim, newer).expect("a file");
    symlink(&victim, &file).expect("a link");
    assert!(matches!(Record::read(&world.state()), Loaded::Damaged(_)));
    fs::remove_file(&file).expect("the case's own link");
    // Words that are not a step's, and a failure word of the network step, are not carried on.
    fs::write(
        &file,
        r#"{"version":1,"steps":{"network":"failed","shell":"done","bogus":"done"}}"#,
    )
    .expect("a record");
    let read = found(&world);
    assert!(read.holds(Step::Shell));
    assert!(
        !read.holds(Step::Network),
        "only a success word counts as done"
    );
    assert_eq!(read.steps.len(), 1);
}

#[test]
fn a_record_that_is_newer_or_too_large_to_read_is_kept_byte_for_byte() {
    let newer = r#"{"version":2,"steps":{"shell":"done"},"future":true}"#.to_owned();
    let large = format!(r#"{{"version":2,"pad":"{}"}}"#, "x".repeat(70 * 1024));
    for (name, text) in [("newer", newer), ("large", large)] {
        let world = World::new();
        let file = world.state().join("setup.json");
        fs::write(&file, &text).expect("a record");
        let read = Record::read(&world.state());
        assert!(
            matches!(
                (&read, name),
                (Loaded::Newer(_), "newer") | (Loaded::Large(_), "large")
            ),
            "{name}"
        );
        // A run that changes something does not replace it.
        let host = world.with_everything();
        let stand = Stand::new();
        let mut record = Record::start_from(&read);
        let results = execute(&host, &skipping(&["pair"]), &stand, &mut record);
        assert!(acted(&results), "{name}: the run changed something");
        let kept = record
            .keep(&read, &world.state(), acted(&results))
            .expect("kept");
        assert!(matches!(kept, Wrote::Unchanged), "{name}");
        assert_eq!(
            fs::read(&file).expect("the record"),
            text.as_bytes(),
            "{name}: the record is as it was"
        );
    }
}

#[test]
fn a_profile_that_the_block_would_make_too_large_to_read_is_refused() {
    let directory = Path::new("/opt/kr/bin");
    let block = path::block(Syntax::Posix, directory).expect("a block");
    let room = usize::try_from(path::READ_LIMIT).expect("a size") - path::addition(&block).len();
    // A file that the block brings exactly to the limit is written, and the next run reads it.
    let world = World::new();
    let profile = zshrc_profile(&world);
    fs::write(world.zshrc(), vec![b'#'; room]).expect("a profile");
    let added = add_block(&profile, &world.home(), directory).expect("written");
    assert_eq!(added, Added::Written);
    assert_eq!(
        fs::metadata(world.zshrc()).expect("metadata").len(),
        path::READ_LIMIT
    );
    assert!(matches!(
        path::held(&profile, &world.home(), directory),
        Ok(path::Held::Yes)
    ));
    // One byte more would leave a file that the next run cannot read: nothing is written.
    let world = World::new();
    let profile = zshrc_profile(&world);
    fs::write(world.zshrc(), vec![b'#'; room + 1]).expect("a profile");
    let before = fs::read(world.zshrc()).expect("the profile");
    assert!(add_block(&profile, &world.home(), directory).is_err());
    assert_eq!(fs::read(world.zshrc()).expect("the profile"), before);
}

#[test]
fn a_record_that_equals_the_one_read_is_not_written_again() {
    let world = World::new();
    let host = world.with_everything();
    let mut record = Record::default();
    let first = execute(&host, &yes(), &Stand::new(), &mut record);
    assert!(acted(&first), "the first run changed something");
    let written = record
        .keep(&Loaded::Absent, &world.state(), acted(&first))
        .expect("written");
    assert!(matches!(written, Wrote::Written(_)));
    let file = world.state().join("setup.json");
    let before = fs::read(&file).expect("the record");
    // A run that acted and came to the very record that it read has nothing new to keep.
    let read = Record::read(&world.state());
    assert!(matches!(read, Loaded::Found(_)));
    let again = record.keep(&read, &world.state(), true).expect("kept");
    assert!(
        matches!(again, Wrote::Unchanged),
        "a record that equals the one read is not written again"
    );
    assert_eq!(fs::read(&file).expect("the record"), before);
}

/// The line that heads the opening's list and the line under it.
const OPENING_HEADING: &str = "Where it can, KalaReach setup will:";
const OPENING_SKIPS: &str = "It skips what is done already, and what was turned off.";
const TERMINALS_LINE: &str = "  - new terminal windows open as sessions; output is kept up to 7 days and your phone can open them";
const AGENTS_LINE: &str = "  - connect Claude Code and Codex where they are installed (adds KalaReach's hooks to their settings)";

/// The line of the opening for the step that joins the network.
const NETWORK_LINE: &str = "  - join the network, so that your phone can reach this computer";

/// The fixture keeps the store outside the home folder and off PATH.
fn installed_prompt(host: &Host) -> String {
    format!(
        "Press Enter to go on, or Ctrl-C to stop. To resume, run \"{}\" setup",
        host.kr_directory.join("kr").display()
    )
}

/// Runs the whole of `plan` on `host` against `stand`, and gives the lines that the run said before
/// its first prompt, where the first prompt is the opening's.
fn said_before_the_first_prompt(host: &Host, plan: &Plan, stand: &Stand) -> Vec<String> {
    let _completion = run_steps(host, plan, stand, false);
    let events = stand.events.borrow();
    let prompt = events
        .iter()
        .position(|event| matches!(event, Event::Asked(_)))
        .expect("the opening asks");
    assert_eq!(
        events[prompt],
        Event::Asked(installed_prompt(host)),
        "the first prompt is the opening's"
    );
    events[..prompt]
        .iter()
        .filter_map(|event| match event {
            Event::Said(line) => Some(line.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_opening_of_a_mac_with_a_battery_and_both_agents() {
    let world = World::new();
    let mut host = world.with_everything();
    host.macos = true;
    host.machine = Machine {
        battery: true,
        desktop: true,
        remote: false,
        uid: 1000,
    };
    let said = said_before_the_first_prompt(&host, &asking(), &Stand::new());
    assert_eq!(
        said,
        [
            OPENING_HEADING,
            "  - put kr on your search path and into your shell",
            NETWORK_LINE,
            "  - start KalaReach now, and each time you sign in",
            "  - keep this computer awake while an agent works (mains power only)",
            TERMINALS_LINE,
            AGENTS_LINE,
            "  - sign this computer in, then pair your phone (it can then control this computer's terminals)",
            OPENING_SKIPS,
        ]
    );
}

#[test]
fn the_opening_of_a_linux_desktop_with_no_battery_and_one_agent() {
    let world = World::new();
    world.program("git");
    world.program("codex");
    let host = linux(&world, true, false);
    let said = said_before_the_first_prompt(&host, &asking(), &Stand::new());
    assert_eq!(
        said,
        [
            OPENING_HEADING,
            "  - put kr on your search path and into your shell",
            NETWORK_LINE,
            "  - start KalaReach now, each time you sign in, and each time this computer starts (your user services then start at boot)",
            "  - keep this computer awake while an agent works",
            TERMINALS_LINE,
            AGENTS_LINE,
            "  - sign this computer in, then pair your phone (it can then control this computer's terminals)",
            OPENING_SKIPS,
        ]
    );
}

#[test]
fn the_opening_of_a_linux_server_where_the_boot_start_applies() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().holding("keys-directory");
    let said = said_before_the_first_prompt(&host, &asking(), &stand);
    assert_eq!(
        said,
        [
            OPENING_HEADING,
            "  - put kr on your search path and into your shell",
            NETWORK_LINE,
            "  - start KalaReach now, and each time this computer starts (your user services then start at boot)",
            "  - keep this computer awake while an agent works",
            TERMINALS_LINE,
            AGENTS_LINE,
            "  - sign this computer in, then pair your phone (it can then control this computer's terminals)",
            OPENING_SKIPS,
        ]
    );
}

#[test]
fn a_step_that_is_skipped_has_no_line_in_the_opening() {
    let world = World::new();
    let host = world.with_everything();
    let plan = skipping(&["path", "shell", "agents", "account"]);
    let said = said_before_the_first_prompt(&host, &plan, &Stand::new());
    assert_eq!(
        said,
        [
            OPENING_HEADING,
            NETWORK_LINE,
            "  - start KalaReach now, and each time this computer starts (your user services then start at boot)",
            "  - keep this computer awake while an agent works",
            TERMINALS_LINE,
            "  - pair your phone (it can then control this computer's terminals)",
            OPENING_SKIPS,
        ]
    );
}

#[test]
fn the_opening_names_the_choice_of_the_start_only_where_no_start_line_covers_it() {
    let world = World::new();
    let host = world.with_everything();
    let choice = "  - let KalaReach start on its own (not as a system service)".to_owned();
    // The list has a start line (the run starts the host now): it covers the choice.
    let said = said_before_the_first_prompt(&host, &asking(), &Stand::new());
    assert!(!said.contains(&choice), "{said:?}");
    // The start and the boot start are skipped, and a server has no login item: no start line is
    // left, and the choice has a line of its own.
    let said = said_before_the_first_prompt(&host, &skipping(&["start", "boot"]), &Stand::new());
    assert!(said.contains(&choice), "{said:?}");
    // Where the choice is skipped too, the list has no line for it.
    let said = said_before_the_first_prompt(
        &host,
        &skipping(&["start", "boot", "startup"]),
        &Stand::new(),
    );
    assert!(!said.contains(&choice), "{said:?}");
}

#[test]
fn the_opening_has_no_sign_in_and_no_pairing_line_inside_a_session() {
    let world = World::new();
    let mut host = world.with_everything();
    host.in_session = true;
    let stand = Stand::new().holding("daemon");
    let said = said_before_the_first_prompt(&host, &asking(), &stand);
    assert!(
        said.iter().all(
            |line| !line.contains("sign this computer in") && !line.contains("pair your phone")
        ),
        "{said:?}"
    );
}

#[test]
fn the_opening_has_no_boot_start_where_the_boot_start_or_lingering_is_skipped() {
    for skipped in ["boot", "linger"] {
        let world = World::new();
        let host = world.with_everything();
        let stand = Stand::new().holding("keys-directory");
        let said = said_before_the_first_prompt(&host, &skipping(&[skipped]), &stand);
        assert!(
            said.iter()
                .all(|line| !line.contains("this computer starts")),
            "{skipped}: {said:?}"
        );
        assert!(
            said.contains(&"  - start KalaReach now".to_owned()),
            "{skipped}: {said:?}"
        );
        let calls = stand.calls();
        assert!(
            !calls.contains(&Call::StartupBoot) && !calls.contains(&Call::LingerEnable),
            "{skipped}: neither half runs alone: {calls:?}"
        );
    }
    // The control: where neither half is skipped and the boot line stands, the opening names the
    // boot start and the run takes both halves of it, lingering with the boot start.
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().holding("keys-directory");
    let said = said_before_the_first_prompt(&host, &asking(), &stand);
    assert!(
        said.iter()
            .any(|line| line.starts_with("  - ") && line.contains("this computer starts")),
        "{said:?}"
    );
    let calls = stand.calls();
    assert!(
        calls.contains(&Call::StartupBoot) && calls.contains(&Call::LingerEnable),
        "{calls:?}"
    );
}

#[test]
fn the_run_takes_only_the_steps_that_the_opening_lists_under_each_skip() {
    let mut skips: Vec<Option<&str>> = vec![None];
    skips.extend(
        Step::ALL
            .iter()
            .filter(|step| **step != Step::Check)
            .map(|step| Some(step.id())),
    );
    for skipped in skips {
        let world = World::new();
        for name in ["git", "claude", "codex"] {
            world.program(name);
        }
        let host = linux(&world, true, true);
        let stand = Stand::new().holding("keys-directory");
        let names: Vec<&str> = skipped.into_iter().collect();
        let _completion = run_steps(&host, &skipping(&names), &stand, false);
        let said = stand.said();
        let listed = |words: &str| {
            said.iter()
                .any(|line| line.starts_with("  - ") && line.contains(words))
        };
        let calls = stand.calls();
        let attached = stand.attached();
        // A start line covers the choice of how the host starts; the choice has a line of its own
        // only where the list has no start line.
        let start_line = listed("start KalaReach");
        // The path's line names only the half that the run does: the search path, the shell's
        // entry, or both, so each half is judged by its own words.
        let work = [
            ("on your search path", world.zshrc().exists()),
            ("into your shell", calls.contains(&Call::ShellInstall)),
            (
                "let KalaReach start on its own",
                calls.contains(&Call::StartupStandalone) && !start_line,
            ),
            ("join the network", calls.contains(&Call::NetworkJoin)),
            ("start KalaReach now", calls.contains(&Call::Restart)),
            (
                "each time you sign in",
                calls.contains(&Call::LoginItemInstall),
            ),
            (
                "each time this computer starts",
                calls.contains(&Call::StartupBoot),
            ),
            (
                "keep this computer awake",
                calls.contains(&Call::PowerMains),
            ),
            (
                "connect",
                calls
                    .iter()
                    .any(|call| matches!(call, Call::SkillInstall(_))),
            ),
            (
                "sign this computer in",
                calls.contains(&Call::AccountSignIn),
            ),
            ("pair your phone", attached.contains(&Call::Pair)),
        ];
        // The list is fixed: it names what the run can do. A step that ran is in it, and a step
        // that the person skipped is not.
        let skipped_words = |step: &str| match step {
            "path" => Some("on your search path"),
            "shell" => Some("into your shell"),
            "network" => Some("join the network"),
            "start" => Some("start KalaReach now"),
            "login" => Some("each time you sign in"),
            "boot" | "linger" => Some("each time this computer starts"),
            "power" => Some("keep this computer awake"),
            "agents" => Some("connect"),
            "account" => Some("sign this computer in"),
            "pair" => Some("pair your phone"),
            _ => None,
        };
        for (words, ran) in work {
            assert!(
                !ran || listed(words),
                "skipping {skipped:?}: `{words}` ran and is not listed; said {said:?}; ran {calls:?}; attached {attached:?}"
            );
            if skipped.is_none() && !words.starts_with("let KalaReach") {
                assert!(
                    listed(words),
                    "skipping nothing: `{words}` is not listed: {said:?}"
                );
            }
        }
        if let Some(words) = skipped.and_then(skipped_words) {
            assert!(
                !listed(words),
                "skipping {skipped:?}: `{words}` is listed: {said:?}"
            );
        }
        // Lingering is the other half of the boot start: it runs with the boot start or not at all.
        if !listed("each time this computer starts") {
            assert!(
                !calls.contains(&Call::LingerEnable),
                "skipping {skipped:?}: lingering ran with no boot start in the list: {calls:?}"
            );
        }
    }
}

#[test]
fn a_login_item_whose_status_cannot_be_read_changes_nothing_and_the_step_says_so() {
    let world = World::new();
    let host = linux(&world, true, false);
    let plan = only(&[Step::Login], false);
    // The command fails, or says a document that holds no state: neither is "not installed".
    let failing = Stand::new().unreadable("kr host login-item install");
    let stateless = Stand::new().replying("kr host login-item install", "{}");
    for (what, stand) in [("a failure", failing), ("no state", stateless)] {
        let results = execute(&host, &plan, &stand, &mut Record::default());
        let login = outcome(&results, Step::Login);
        assert!(
            matches!(login, Outcome::CouldNotRead(_)) && !login.fails(),
            "{what}: {login:?}"
        );
        let said = login.detail().expect("a detail").to_string();
        assert!(said.contains("kr host login-item status"), "{what}: {said}");
        assert!(
            !stand.actions().contains(&Call::LoginItemInstall),
            "{what}: {:?}",
            stand.actions()
        );
    }
}

#[test]
fn the_join_of_the_network_has_a_line_and_waits_for_the_enter() {
    let world = World::new();
    let host = world.with_everything();
    let profile = zshrc_profile(&world);
    add_block(&profile, &world.home(), &host.kr_directory).expect("the block");
    let done = [
        "shell",
        "startup",
        "claude-code",
        "codex",
        "daemon",
        "signed-in",
        "keys-keyring",
        "power",
    ];
    let stand = Stand::new().already(&done).holding("paired");
    let said = said_before_the_first_prompt(&host, &asking(), &stand);
    assert!(said.contains(&NETWORK_LINE.to_owned()), "{said:?}");
    let prompt = index_of(&stand, "the prompt", |event| {
        matches!(event, Event::Asked(_))
    });
    let join = index_of(&stand, "the join", |event| {
        *event == Event::Ran(Call::NetworkJoin)
    });
    assert!(prompt < join, "the join stands after the Enter");
    // The record of an earlier run that joined makes no join: the one rule is the record's.
    let world = World::new();
    let host = world.with_everything();
    let profile = zshrc_profile(&world);
    add_block(&profile, &world.home(), &host.kr_directory).expect("the block");
    an_earlier_run_did(&world, &["network"]);
    let stand = Stand::new().already(&done).holding("paired");
    let _completion = run_steps(&host, &asking(), &stand, false);
    assert_eq!(stand.asks(), 1, "the list is fixed, so the run asks once");
    assert!(stand.actions().is_empty() && stand.attached().is_empty());
}

#[test]
fn a_run_with_yes_says_no_opening_and_waits_for_nothing() {
    let world = World::new();
    let stand = Stand::new();
    let _completion = run_steps(&world.with_everything(), &yes(), &stand, false);
    assert_eq!(stand.asks(), 0);
    assert!(
        stand
            .said()
            .iter()
            .all(|line| !line.contains("KalaReach setup will")),
        "{:?}",
        stand.said()
    );
}

/// The calls that make the host start by itself, change the computer's power policy or make a
/// terminal program's windows sessions.
fn is_start_by_itself_or_power(call: &Call) -> bool {
    matches!(
        call,
        Call::LoginItemInstall
            | Call::StartupBoot
            | Call::LingerEnable
            | Call::PowerMains
            | Call::TerminalProfileInstall(_)
    )
}

#[test]
fn under_yes_and_json_the_four_steps_that_start_by_themselves_or_change_power_answer_no() {
    for step in [
        Step::Login,
        Step::Boot,
        Step::Linger,
        Step::Power,
        Step::Terminals,
    ] {
        let world = World::new();
        world.program("git");
        let host = linux(&world, true, true);
        let stand = Stand::new()
            .holding("keys-directory")
            .holding("terminal-present");
        let results = execute(&host, &yes(), &stand, &mut Record::default());
        assert!(
            matches!(outcome(&results, step), Outcome::Declined),
            "{step:?}: {:?}",
            outcome(&results, step)
        );
        assert!(
            !stand.calls().iter().any(is_start_by_itself_or_power),
            "{step:?}: {:?}",
            stand.calls()
        );
    }
    // `--json` is `--yes` that writes a document: the run goes through the whole of `run_steps`,
    // and none of the four is taken there either.
    let world = World::new();
    world.program("git");
    let host = linux(&world, true, true);
    let stand = Stand::new().holding("keys-directory");
    let _completion = run_steps(&host, &yes(), &stand, true);
    assert!(
        !stand.calls().iter().any(is_start_by_itself_or_power),
        "{:?}",
        stand.calls()
    );
    assert_eq!(stand.asks(), 0, "--json waits for nothing");
}

#[test]
fn in_a_terminal_the_four_steps_that_start_by_themselves_or_change_power_are_taken() {
    let world = World::new();
    world.program("git");
    let host = linux(&world, true, true);
    let stand = Stand::new().holding("keys-directory");
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    for step in [Step::Login, Step::Boot, Step::Linger, Step::Power] {
        assert!(
            matches!(outcome(&results, step), Outcome::Done),
            "{step:?}: {:?}",
            outcome(&results, step)
        );
    }
    let calls = stand.calls();
    for call in [
        Call::LoginItemInstall,
        Call::StartupBoot,
        Call::LingerEnable,
        Call::PowerMains,
    ] {
        assert!(calls.contains(&call), "{call:?} in {calls:?}");
    }
}

#[test]
fn after_the_opening_only_the_pairing_waits_for_the_person() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new();
    let _completion = run_steps(&host, &asking(), &stand, false);
    let prompts: Vec<String> = stand
        .events
        .borrow()
        .iter()
        .filter_map(|event| match event {
            Event::Asked(prompt) => Some(prompt.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        prompts,
        [installed_prompt(&host)],
        "the opening is the only prompt of the run"
    );
}

#[test]
fn each_step_that_changes_something_says_one_short_line() {
    let world = World::new();
    world.program("git");
    world.program("claude");
    world.program("codex");
    let host = linux(&world, true, true);
    let stand = Stand::new().holding("keys-directory");
    let mut record = Record::default();
    execute(&host, &skipping(&["pair"]), &stand, &mut record);
    let said = stand.said();
    // The search path says each file that it wrote, with the file's own name.
    assert!(
        said[0].starts_with("kr is on your search path in ") && said[0].ends_with('.'),
        "{said:?}"
    );
    // One line for all the files that were written, after the file lines.
    assert_eq!(said[1], "Open a new terminal to use it.", "{said:?}");
    assert_eq!(
        said[2..],
        [
            "Your shell has the KalaReach entry.",
            "KalaReach is running.",
            "Login item installed.",
            "It starts each time this computer starts.",
            "Set to stay awake while an agent works (mains power only).",
            "Claude Code is connected.",
            "Codex is connected. Open Codex once and trust its hooks.",
            "Signing in also lists this computer in your account.",
            "Sign in on the browser page that opened. Setup waits up to ten minutes.",
            "This computer is signed in.",
        ]
    );
}

#[test]
fn what_a_command_printed_is_shown_only_where_it_did_not_finish() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().failing("kr host network --join");
    execute(&host, &skipping(&["pair"]), &stand, &mut Record::default());
    let lines = stand.said();
    // The failed command's own lines are shown, so that the person sees why ...
    let printed = summary_of(&Call::NetworkJoin);
    assert!(
        lines.iter().any(|line| line.as_str() == printed.trim_end()),
        "{lines:?}"
    );
    // ... and no other command's lines are.
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("finished; nothing more to do"))
            .count(),
        1,
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("\"next_steps\"")),
        "{lines:?}"
    );
}

#[test]
fn a_step_that_found_its_work_done_or_had_none_says_nothing() {
    let world = World::new();
    world.program("git");
    world.program("claude");
    world.program("codex");
    let host = linux(&world, false, false);
    let profile = zshrc_profile(&world);
    add_block(&profile, &world.home(), &host.kr_directory).expect("the block");
    let stand = Stand::new().already(&[
        "shell",
        "startup",
        "claude-code",
        "codex",
        "daemon",
        "signed-in",
        "keys-keyring",
        // The power step acts on every computer: its work is done where mains power is chosen.
        "power",
    ]);
    let mut record = Record::default();
    record.steps.insert("network".to_owned(), "done".to_owned());
    execute(&host, &skipping(&["pair"]), &stand, &mut record);
    assert!(stand.said().is_empty(), "{:?}", stand.said());
}

#[test]
fn a_step_that_could_not_finish_keeps_its_full_reason() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().failing("kr host network --join");
    execute(&host, &skipping(&["pair"]), &stand, &mut Record::default());
    let lines = stand.said();
    assert!(
        lines.iter().any(|line| line
            == "Join the network: not done yet: network join did not finish. Run `kr host network --join`"),
        "{lines:?}"
    );
}

#[test]
fn a_sign_in_that_does_not_finish_does_not_fail_the_run_and_the_pairing_still_starts() {
    let world = World::new();
    let stand = Stand::new().failing("kr account sign-in");
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let account = outcome(&results, Step::Account);
    assert!(
        matches!(account, Outcome::Pending(_)) && !account.fails(),
        "{account:?}"
    );
    assert!(
        stand.attached().contains(&Call::Pair),
        "the pairing starts after a sign-in that did not finish"
    );
    let world = World::new();
    let stand = Stand::new().failing("kr account sign-in");
    let completion = run_steps(&world.with_everything(), &asking(), &stand, false);
    assert!(matches!(completion, Completion::Done));
}

#[test]
fn cancelling_before_the_path_step_shows_how_to_resume_in_the_same_shell() {
    let world = World::new();
    let mut host = world.host();
    host.kr_directory = world
        .home()
        .join("Library/Application Support/KalaReach/host/current/bin");
    host.macos = true;
    host.telling = Some(telling());
    let plan = only(&[Step::Path], false);
    let stopped = Stand::new().at_the_end_of_input();
    let run = run_course(&host, &plan, &stopped, false);
    assert!(matches!(run.completion, Completion::Done) && !run.took_a_step);
    assert_eq!(stopped.asks(), 1);
    assert!(stopped.calls().is_empty());
    assert_nothing_was_changed(&world, &stopped);
    assert!(fs::read_dir(world.state()).expect("state").next().is_none());

    // Ctrl-C ends the process, so the command must be visible before the answer.
    let prompt = Event::Asked(
        "Press Enter to go on, or Ctrl-C to stop. To resume, run \
         \"$HOME/Library/Application Support/KalaReach/host/current/bin/kr\" setup"
            .to_owned(),
    );
    let events = stopped.events.borrow();
    let (last, opening) = events.split_last().expect("setup stopped");
    assert_eq!(
        opening.last(),
        Some(&prompt),
        "the installer has not put kr on PATH yet"
    );
    assert_eq!(last, &Event::Said("Setup changed nothing.".to_owned()));

    let resumed = Stand::new().typing(&[""]);
    let run = run_course(&host, &plan, &resumed, false);
    assert!(matches!(run.completion, Completion::Done) && run.took_a_step);
    assert!(resumed.events.borrow().starts_with(opening));
    assert_eq!(resumed.asks(), 1);
    assert!(!resumed.events.borrow().contains(last));
    assert!(resumed.calls().is_empty() && resumed.attached().is_empty());
    assert!(found(&world).holds(Step::Path));
    let profile = fs::read_to_string(world.zshrc()).expect("profile after Enter");
    assert_eq!(count(&profile, path::BEGIN), 1);
    assert!(profile.contains(host.kr_directory.to_str().expect("the install directory")));
}

#[test]
fn the_resume_prompt_keeps_shell_and_terminal_controls_out_of_the_command() {
    let world = World::new();
    let mut host = world.host();
    for name in ["$tools", "a\"b", "line\nbreak", "a\u{1b}b"] {
        host.kr_directory = world.outside().join(name).join("current/bin");
        let stand = Stand::new().at_the_end_of_input();
        let run = run_course(&host, &only(&[Step::Path], false), &stand, false);
        assert!(!run.took_a_step);
        let prompt = Event::Asked(
            "Press Enter to go on, or Ctrl-C to stop. To resume, use the full path to kr followed by setup."
                .to_owned(),
        );
        let events = stand.events.borrow();
        assert!(events.ends_with(&[prompt, Event::Said("Setup changed nothing.".to_owned())]));
    }
}

#[test]
fn a_stop_at_the_opening_changes_nothing_and_writes_no_record() {
    let world = World::new();
    fs::remove_dir(world.state()).expect("the case's own empty folder");
    let mut host = world.with_everything();
    world.program("kr");
    host.kr_directory = world.dir.path().join("bin");
    // EOF returns no answer. Ctrl-C ends the process in the terminal tests.
    let stand = Stand::new()
        .with_identity(Environment::Absent)
        .at_the_end_of_input();
    let completion = run_steps(&host, &asking(), &stand, false);
    assert!(
        matches!(completion, Completion::Done),
        "a stop that the person chose is no failure"
    );
    assert_eq!(stand.asks(), 1, "the opening asks once");
    let prompt = Event::Asked(OPENING_PROMPT.to_owned());
    assert!(stand.events.borrow().contains(&prompt));
    assert!(stand.actions().is_empty(), "{:?}", stand.actions());
    assert!(stand.attached().is_empty());
    // The opening reads no state: no command of kr ran before the stop.
    assert!(
        stand.calls().is_empty(),
        "the opening runs no command: {:?}",
        typed(&stand.calls())
    );
    assert!(!world.state().exists(), "no state folder is made");
    assert!(!world.zshrc().exists(), "no profile is made");
    let said = stand.said();
    assert_eq!(
        said.last().map(String::as_str),
        Some("Setup changed nothing. Run kr setup when you are ready."),
        "{said:?}"
    );
    assert!(
        said.iter().all(|line| !line.contains("KalaReach is ready")),
        "a run that stopped at the opening does not say it is ready: {said:?}"
    );
}

/// Asserts that a run changed nothing: no command that changes anything, no attached command, no
/// state folder and no profile.
fn assert_nothing_was_changed(world: &World, stand: &Stand) {
    assert!(stand.actions().is_empty(), "{:?}", stand.actions());
    assert!(stand.attached().is_empty());
    assert!(!world.state().join("setup.json").exists(), "no record");
    assert!(!world.zshrc().exists(), "no profile is made");
}

/// The notice that follows every command reads and writes, and makes the host's environment where
/// none is there. It follows a setup run only where the run took a step: not after a course with
/// nothing to do, a stop at the Enter or a refusal. Each of those runs, on a computer with no
/// identity, leaves no file at all.
#[test]
fn a_setup_run_that_took_no_step_leaves_no_file_and_nothing_follows_it() {
    let world = World::new();
    fs::remove_dir(world.state()).expect("the case's own empty folder");
    let host = world.with_everything();
    let no_identity = || Stand::new().with_identity(Environment::Absent);

    let every_step_skipped = run_course(&host, &only(&[], false), &no_identity(), false);
    assert!(!every_step_skipped.took_a_step, "an empty course");

    let stand = no_identity().at_the_end_of_input();
    let stopped = run_course(&host, &asking(), &stand, false);
    assert_eq!(stand.asks(), 1, "the opening asked, and the person stopped");
    assert!(!stopped.took_a_step, "a stop at the Enter");

    let mut as_root = host.clone();
    as_root.root = true;
    let refused = run_course(&as_root, &asking(), &no_identity(), false);
    assert!(!refused.took_a_step, "a refusal");

    assert!(!world.state().exists(), "no state folder is made");
    assert!(!world.zshrc().exists(), "no profile is made");

    // The control: a run whose course takes a step, and whose person says yes, took one.
    let stand = no_identity().typing(&[""]);
    let took = run_course(&host, &only(&[Step::Path], false), &stand, false);
    assert_eq!(stand.asks(), 1);
    assert!(took.took_a_step, "a run that wrote the search path");
    assert!(world.zshrc().exists());
}

#[test]
fn a_line_that_was_queued_before_the_prompt_is_thrown_away_and_starts_nothing() {
    let world = World::new();
    // An Enter pressed while the installer ran stands in the terminal's queue. The input then
    // ends: the run stops, because the queued line was never the person's answer.
    let stand = Stand::new().with_queued(&[""]).at_the_end_of_input();
    let completion = run_steps(&world.with_everything(), &asking(), &stand, false);
    assert!(matches!(completion, Completion::Done));
    assert_eq!(stand.discarded(), 1, "the queued line was thrown away");
    assert_eq!(stand.still_queued(), 0);
    assert_eq!(stand.asks(), 1);
    assert_nothing_was_changed(&world, &stand);
    assert_eq!(
        stand.said().last().map(String::as_str),
        Some("Setup changed nothing.")
    );
}

#[test]
fn a_line_with_text_does_not_start_the_run_and_the_prompt_shows_again() {
    let world = World::new();
    let host = world.with_everything();
    // Text, then a line of spaces, then the end of the input: no empty line came.
    let stand = Stand::new().typing(&["go", "  "]);
    let completion = run_steps(&host, &asking(), &stand, false);
    assert!(matches!(completion, Completion::Done));
    assert_eq!(stand.asks(), 3, "the prompt shows again after each line");
    assert_nothing_was_changed(&world, &stand);
    let said = stand.said();
    assert_eq!(
        said.iter()
            .filter(|line| line.as_str() == OPENING_HEADING)
            .count(),
        1,
        "the list shows once: only the prompt's last line shows again: {said:?}"
    );
    let prompts: Vec<_> = stand
        .events
        .borrow()
        .iter()
        .filter_map(|event| match event {
            Event::Asked(prompt) => Some(prompt.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(prompts, vec![installed_prompt(&host); 3]);
}

#[test]
fn an_empty_line_after_a_line_with_text_starts_the_run() {
    let world = World::new();
    let stand = Stand::new().typing(&["go", ""]);
    let plan = skipping(&["account", "pair"]);
    let completion = run_steps(&world.with_everything(), &plan, &stand, false);
    assert!(matches!(completion, Completion::Done));
    assert_eq!(stand.asks(), 2);
    assert!(
        stand.calls().contains(&Call::Restart),
        "the run went on after the empty line: {:?}",
        stand.calls()
    );
}

#[test]
fn a_run_without_a_prompt_discards_nothing_and_reads_nothing() {
    let world = World::new();
    let stand = Stand::new().with_queued(&["", ""]);
    let _completion = run_steps(&world.with_everything(), &yes(), &stand, false);
    assert_eq!(stand.asks(), 0);
    assert_eq!(stand.discarded(), 0);
    assert_eq!(
        stand.still_queued(),
        2,
        "a run with --yes never touches the queue"
    );
}

/// What setup says once the sign-in is started and it waits.
const SIGN_IN_SENTENCE: &str =
    "Sign in on the browser page that opened. Setup waits up to ten minutes.";

/// The index of the first event that `matches`, or a failure that names `what`.
fn index_of(stand: &Stand, what: &str, matches: impl Fn(&Event) -> bool) -> usize {
    stand
        .events
        .borrow()
        .iter()
        .position(matches)
        .unwrap_or_else(|| panic!("{what} never happened"))
}

#[test]
fn the_sign_in_is_waited_for_and_the_pairing_starts_only_after_it_stands() {
    let world = World::new();
    let stand = Stand::new().account_says(vec![
        account_document("signed_out"),
        account_document("waiting_for_browser"),
        account_document("waiting_for_browser"),
        account_document("signed_in"),
    ]);
    // A desktop where the person sits: the page that opened is named, and no address is given.
    let mut host = world.with_everything();
    host.machine.desktop = true;
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert_eq!(
        stand.waited(),
        Duration::from_secs(4),
        "two looks of two seconds"
    );
    assert_eq!(stand.account_reads(), 4);
    let said = stand.said();
    assert_eq!(
        said.iter()
            .filter(|line| line.as_str() == SIGN_IN_SENTENCE)
            .count(),
        1,
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|line| line == "This computer is signed in.")
    );
    let sentence = index_of(
        &stand,
        "the sentence",
        |event| matches!(event, Event::Said(line) if line == SIGN_IN_SENTENCE),
    );
    let last_read = stand
        .events
        .borrow()
        .iter()
        .rposition(|event| matches!(event, Event::Ran(Call::AccountShow)))
        .expect("a read");
    let pairing = index_of(&stand, "the pairing", |event| {
        matches!(event, Event::Attached(Call::Pair))
    });
    assert!(
        sentence < last_read && last_read < pairing,
        "the code is shown only after the sign-in stands"
    );
}

#[test]
fn the_sign_in_line_is_said_before_the_first_read_of_the_wait() {
    let world = World::new();
    let stand = Stand::new()
        .account_says(vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
            account_document("signed_in"),
        ])
        .holding("daemon");
    let mut host = world.with_everything();
    host.machine.desktop = true;
    execute(
        &host,
        &only(&[Step::Account], false),
        &stand,
        &mut Record::default(),
    );
    let events = stand.events.borrow();
    let started = events
        .iter()
        .position(|event| *event == Event::Ran(Call::AccountSignIn))
        .expect("the sign-in ran");
    let sentence = events
        .iter()
        .position(|event| matches!(event, Event::Said(line) if line == SIGN_IN_SENTENCE))
        .expect("the sign-in line");
    let first_read = events
        .iter()
        .enumerate()
        .position(|(place, event)| place > started && *event == Event::Ran(Call::AccountShow))
        .expect("a read of the wait");
    assert!(
        started < sentence && sentence < first_read,
        "the line stands after the command and before the first read: {events:?}"
    );
}

#[test]
fn a_sign_in_that_stays_open_is_waited_for_ten_minutes_and_then_the_run_goes_on() {
    let world = World::new();
    let stand = Stand::new().account_says(vec![
        account_document("signed_out"),
        account_document("waiting_for_browser"),
    ]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    // The step is not done yet and is no failure: the sign-in still waits for the browser, and the
    // closing line says that once.
    let account = outcome(&results, Step::Account);
    assert!(
        matches!(account, Outcome::Blocked(_)) && !account.fails(),
        "{account:?}"
    );
    assert_eq!(stand.waited(), Duration::from_secs(600));
    assert!(stand.attached().contains(&Call::Pair), "the run goes on");
    let words = outcome(&results, Step::Account)
        .detail()
        .expect("the step's own words")
        .to_string();
    assert!(words.contains("still waits for the browser"), "{words}");
    assert!(has_command(&next_commands(&results), "kr account show"));
}

/// What a case of the wait's bound looks for in the run: where the wait did not end exactly at its
/// bound, where a read had no time left to run, and where a read could end after the bound. The
/// case asserts that none is found.
fn where_the_wait_left_its_bound(stand: &Stand) -> Vec<String> {
    let bound = Duration::from_secs(600);
    let mut found = Vec::new();
    if stand.waited() != bound {
        found.push(format!("the wait ended at {:?}", stand.waited()));
    }
    let reads = stand.bounded_reads();
    if reads.is_empty() {
        found.push("the wait did not read the state".to_owned());
    }
    for (within, began) in reads {
        if within < Duration::from_secs(1) {
            found.push(format!(
                "a read began at {began:?} with a bound of {within:?}, under a second"
            ));
        }
        if began + within > bound {
            found.push(format!(
                "a read of {within:?} began at {began:?} and could end after the bound"
            ));
        }
    }
    found
}

#[test]
fn a_slow_read_never_runs_the_wait_past_its_bound() {
    let world = World::new();
    // Each read takes two minutes, as a daemon that does not answer makes it take. Reads that the
    // run does not limit would end after the ten minutes.
    let stand = Stand::new()
        .account_says(vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
        ])
        .with_slow_reads(Duration::from_secs(120));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let left = where_the_wait_left_its_bound(&stand);
    assert!(left.is_empty(), "{left:?}");
    let account = outcome(&results, Step::Account);
    assert!(
        matches!(account, Outcome::Blocked(_)) && !account.fails(),
        "{account:?}"
    );
    let words = outcome(&results, Step::Account)
        .detail()
        .expect("the step's own words")
        .to_string();
    assert!(words.contains("still waits for the browser"), "{words}");
    assert!(has_command(&next_commands(&results), "kr account show"));
}

#[test]
fn the_last_sleep_of_the_wait_ends_at_the_bound_and_no_read_follows_it() {
    let world = World::new();
    // The first read leaves one second of the ten minutes: the sleep is that one second, and the
    // wait ends with the read it has, never with a read that has no time left.
    let stand = Stand::new()
        .account_says(vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
        ])
        .with_slow_reads(Duration::from_secs(599));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let left = where_the_wait_left_its_bound(&stand);
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(stand.bounded_reads().len(), 1, "no read after the bound");
    let account = outcome(&results, Step::Account);
    assert!(
        matches!(account, Outcome::Blocked(_)) && !account.fails(),
        "{account:?}"
    );
}

#[test]
fn a_sign_in_that_ended_without_a_sign_in_ends_the_wait_and_the_run_goes_on() {
    let world = World::new();
    let stand = Stand::new().account_says(vec![
        account_document("signed_out"),
        account_document("waiting_for_browser"),
        account_document("ended"),
    ]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Account),
        Outcome::Pending(_)
    ));
    assert_eq!(stand.waited(), Duration::from_secs(2));
    assert!(stand.attached().contains(&Call::Pair));
    assert!(
        has_command(&next_commands(&results), SIGN_IN_COMMAND),
        "{:?}",
        next_commands(&results)
    );
}

/// What setup says where a sign-in is open and it has no address for it.
const NO_ADDRESS_WORDS: &str = "a sign-in is open, but setup has no address for it. Run `kr account sign-in` for a new one, then `kr setup` again";

/// The step's line that carries them: the step's name, its word, and the words.
fn no_address_line() -> String {
    format!(
        "{}: not done yet: {NO_ADDRESS_WORDS}",
        Step::Account.title()
    )
}

#[test]
fn a_sign_in_that_is_open_with_no_address_is_not_waited_for_in_any_of_its_three_states() {
    let world = World::new();
    let reads = || {
        vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
        ]
    };
    // The command failed; the command was ended at its limit (setup sees a failure that wrote
    // nothing of its own); the command ended with success and its answer is not its document.
    let states = [
        ("failed", Stand::new().failing("kr account sign-in")),
        (
            "ended at its limit",
            Stand::new().failing_with("kr account sign-in", "", "ended at its limit"),
        ),
        (
            "not its document",
            Stand::new().printing_on_sign_in("signing in\n"),
        ),
    ];
    for (name, stand) in states {
        let stand = stand.account_says(reads());
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        let said = stand.said();
        let line = no_address_line();
        assert_eq!(
            said.iter().filter(|said| **said == line).count(),
            1,
            "{name}: {said:?}"
        );
        assert!(
            said.iter().all(|line| !line.contains("Setup waits")),
            "{name}: {said:?}"
        );
        assert_eq!(stand.waited(), Duration::ZERO, "{name}: no wait");
        assert_eq!(stand.account_reads(), 2, "{name}: one read, then one");
        let account = outcome(&results, Step::Account);
        assert!(
            matches!(account, Outcome::Pending(_)) && !account.fails(),
            "{name}: {account:?}"
        );
        assert!(stand.attached().contains(&Call::Pair), "{name}: goes on");
    }
}

#[test]
fn a_sign_in_that_is_finishing_with_no_address_is_still_waited_for() {
    let world = World::new();
    // The person signed in at the browser already: the wait goes on and says its one sentence.
    let stand = Stand::new()
        .failing("kr account sign-in")
        .account_says(vec![
            account_document("signed_out"),
            account_document("finishing"),
            account_document("finishing"),
            account_document("signed_in"),
        ]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert_eq!(stand.waited(), Duration::from_secs(4));
    let said = stand.said();
    assert_eq!(
        said.iter()
            .filter(|line| line.as_str() == "Setup waits up to ten minutes.")
            .count(),
        1,
        "{said:?}"
    );
    assert!(
        said.iter().all(|line| !line.contains(NO_ADDRESS_WORDS)),
        "{said:?}"
    );
}

#[test]
fn no_read_of_the_wait_starts_with_less_than_a_second_of_it_left() {
    let world = World::new();
    // The first read leaves half a second; and the first read leaves two and a half seconds, so
    // that the sleep leaves half a second. Neither is followed by a read.
    for (takes, name) in [
        (Duration::from_millis(599_500), "after the first read"),
        (Duration::from_millis(597_500), "after the sleep"),
    ] {
        let stand = Stand::new()
            .account_says(vec![
                account_document("signed_out"),
                account_document("waiting_for_browser"),
            ])
            .with_slow_reads(takes);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        let reads = stand.bounded_reads();
        assert_eq!(reads.len(), 1, "{name}: {reads:?}");
        let account = outcome(&results, Step::Account);
        assert!(
            matches!(account, Outcome::Blocked(_)) && !account.fails(),
            "{name}: {account:?}"
        );
    }
}

#[test]
fn the_last_network_read_keeps_to_the_limit_of_the_wait() {
    let world = World::new();
    let answers = || {
        vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
            account_document("signed_in_without_the_right"),
        ]
    };
    let ten_minutes = Duration::from_secs(600);
    // Three seconds are left when the sign-in is read: the network read has that bound.
    let stand = Stand::new()
        .account_says(answers())
        .with_slow_reads(Duration::from_millis(297_500));
    execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let reads = stand.bounded_reads();
    assert_eq!(
        reads.last(),
        Some(&(Duration::from_secs(3), Duration::from_secs(597))),
        "{reads:?}"
    );
    assert!(
        reads
            .iter()
            .all(|(within, began)| *began + *within <= ten_minutes),
        "{reads:?}"
    );
    assert!(stand.waited() <= ten_minutes, "{:?}", stand.waited());
    // Nothing is left when the sign-in is read: no network read is made, and the words say so.
    let stand = Stand::new()
        .account_says(answers())
        .with_slow_reads(Duration::from_secs(299));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(stand.bounded_reads().len(), 2);
    assert!(
        !stand
            .events
            .borrow()
            .contains(&Event::Ran(Call::NetworkShow)),
        "no network read with the wait over"
    );
    assert!(blocked_words(&results).contains("could not read the network configuration"));
}

/// Writes the record of an earlier run that did the work of these steps.
fn an_earlier_run_did(world: &World, steps: &[&str]) {
    let entries: Vec<String> = steps
        .iter()
        .map(|step| format!(r#""{step}":"done""#))
        .collect();
    fs::write(
        world.state().join("setup.json"),
        format!(r#"{{"version":1,"steps":{{{}}}}}"#, entries.join(",")),
    )
    .expect("a record");
}

#[test]
fn work_that_an_earlier_run_did_and_that_is_absent_now_is_not_done_again() {
    let world = World::new();
    world.program("git");
    an_earlier_run_did(
        &world,
        &["path", "shell", "login", "boot", "linger", "power"],
    );
    let host = linux(&world, true, true);
    // The record names the files of the search path block: they hold none now.
    let Choice::Files(files) = path::choose(&host.layout, host.shell.as_deref(), host.macos) else {
        panic!("a shell with files");
    };
    let named: Vec<String> = files
        .iter()
        .map(|profile| format!("{:?}", profile.file.display().to_string()))
        .collect();
    fs::write(
        world.state().join("setup.json"),
        format!(
            r#"{{"version":1,"steps":{{"path":"done","shell":"done","login":"done","boot":"done","linger":"done","power":"done"}},"path_files":[{}]}}"#,
            named.join(",")
        ),
    )
    .expect("a record");
    let stand = Stand::new().holding("keys-directory");
    let _completion = run_steps(&host, &asking(), &stand, false);
    let said = stand.said();
    for title in [
        "Put kr on your search path",
        "Set up the shell entry",
        "Start the host when you sign in",
        "Start the host when the system starts",
        "Keep this computer awake while an agent works",
    ] {
        assert!(
            said.iter()
                .any(|line| line.starts_with(&format!("{title}: left off: "))),
            "{title}: {said:?}"
        );
    }
    let calls = stand.calls();
    assert!(
        !calls.iter().any(is_start_by_itself_or_power) && !calls.contains(&Call::ShellInstall),
        "{calls:?}"
    );
    assert!(!world.zshrc().exists(), "the profile was not written again");
    // The control: with no record of those steps, the same system gets every one of them.
    let world = World::new();
    world.program("git");
    let stand = Stand::new().holding("keys-directory");
    let said = said_before_the_first_prompt(&linux(&world, true, true), &asking(), &stand);
    assert!(
        said.iter()
            .any(|line| line.contains("keep this computer awake")),
        "{said:?}"
    );
    assert!(stand.calls().contains(&Call::PowerMains));
}

#[test]
fn the_power_step_leaves_a_setting_that_it_could_not_read_as_it_is_and_says_so() {
    // The member `setting_declared` is `null` where the host's configuration cannot be read: the
    // person may have chosen any value, so none is written over it.
    let world = World::new();
    let host = linux(&world, true, true);
    let stand = Stand::new().holding("daemon").holding("power-unread");
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    let Outcome::CouldNotRead(words) = outcome(&results, Step::Power) else {
        panic!("{:?}", outcome(&results, Step::Power));
    };
    let words = words.said();
    assert!(words.contains("nothing was changed"), "{words}");
    assert!(words.contains("kr host power"), "{words}");
    assert!(
        !stand.calls().contains(&Call::PowerMains),
        "{:?}",
        stand.calls()
    );
}

#[test]
fn a_run_where_every_step_is_already_done_keeps_no_record() {
    let world = World::new();
    fs::remove_dir(world.state()).expect("the case's own empty folder");
    let host = world.with_everything();
    let profile = zshrc_profile(&world);
    let added = add_block(&profile, &world.home(), &host.kr_directory).expect("the block");
    assert_eq!(added, Added::Written);
    // The boot start does not apply (the keys are in a keyring), and mains power is chosen already.
    let stand = Stand::new().already(&[
        "shell",
        "startup",
        "claude-code",
        "codex",
        "daemon",
        "signed-in",
        "keys-keyring",
        "power",
    ]);
    let mut record = Record::default();
    record.steps.insert("network".to_owned(), "done".to_owned());
    let baseline = Record::default();
    let results = execute(&host, &skipping(&["pair"]), &stand, &mut record);
    assert!(matches!(
        outcome(&results, Step::Path),
        Outcome::AlreadyDone
    ));
    assert!(matches!(
        outcome(&results, Step::Shell),
        Outcome::AlreadyDone
    ));
    assert!(stand.actions().is_empty(), "{:?}", stand.actions());
    assert_ne!(
        record, baseline,
        "the record differs from the one that was read"
    );
    assert!(!acted(&results));
    let kept = record
        .keep(&Loaded::Absent, &world.state(), acted(&results))
        .expect("kept");
    assert!(matches!(kept, Wrote::Unchanged));
    assert!(!world.state().exists(), "no state folder is made");
}

/// The entry from a loose program (this test program is not named `kr`): the refusal comes before
/// anything is read or made, so the case's own home, state and run folders stay as they were.
#[tokio::test]
async fn a_program_that_is_not_named_kr_is_refused_and_makes_nothing() {
    let world = World::new();
    let run = world.dir.path().join("run");
    let paths = HostPaths::new(&run, world.state()).expect("the case's own roots");
    let arguments = SetupArguments {
        skip: Vec::new(),
        yes: true,
    };
    match first_run(&paths, &arguments, false).await {
        Err(CliError::Usage(words)) => assert!(
            words.to_string().contains("only as the program named kr"),
            "{words}"
        ),
        Err(_) => panic!("the refusal is a usage refusal"),
        Ok(_) => panic!("a loose program is refused"),
    }
    for folder in [world.home(), world.state()] {
        assert!(
            fs::read_dir(&folder).expect("a folder").next().is_none(),
            "nothing is made in {}",
            folder.display()
        );
    }
    assert!(!run.exists(), "no run folder is made");
}

/// The glue of the entry hands the acted flag and the record that was read to `Record::keep`: a
/// run with `--yes` in which a step ran writes the record.
#[test]
fn a_run_with_yes_in_which_a_step_ran_writes_the_record() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new();
    let _completion = run_steps(&host, &yes(), &stand, false);
    assert_eq!(
        found(&world).path_files,
        vec![world.zshrc()],
        "the record names the file that holds the block"
    );
}

/// A record that names a step that no longer exists is read, and the name is not carried on: the
/// run says nothing of it.
#[test]
fn a_record_that_names_the_removed_terminal_step_is_read_without_a_note() {
    let world = World::new();
    fs::write(
        world.state().join(Record::FILE),
        r#"{"version":1,"steps":{"terminal":"done","shell":"done"},"path_files":[]}"#,
    )
    .expect("a record");
    let Loaded::Found(record) = Record::read(&world.state()) else {
        panic!("a record that names the terminal step is read");
    };
    assert!(record.holds(Step::Shell));
    assert!(
        !record.steps.contains_key("terminal"),
        "a name that is no step is not carried on: {:?}",
        record.steps
    );
    let stand = Stand::new();
    let _completion = run_steps(
        &world.with_everything(),
        &skipping(&["pair"]),
        &stand,
        false,
    );
    assert!(
        stand
            .said()
            .iter()
            .all(|line| !line.contains("setup record")),
        "{:?}",
        stand.said()
    );
}

/// A run in which no step ran writes no record, though the record differs from the one read.
#[test]
fn a_run_in_which_no_step_ran_writes_no_record() {
    let world = World::new();
    let host = world.with_everything();
    let profile = zshrc_profile(&world);
    add_block(&profile, &world.home(), &host.kr_directory).expect("the block");
    // Every step finds its work done, and the run is the person's own, at the keyboard.
    let stand = Stand::new().already(&[
        "shell",
        "startup",
        "claude-code",
        "codex",
        "daemon",
        "signed-in",
        "keys-keyring",
        "power",
    ]);
    // A record of this format: one of any other version is not read as this run's own.
    let mut done = Record {
        version: Record::VERSION,
        ..Record::default()
    };
    done.steps.insert("network".to_owned(), "done".to_owned());
    done.write(&world.state()).expect("the record");
    let before = fs::read(world.state().join(Record::FILE)).expect("the record");
    let _completion = run_steps(&host, &skipping(&["pair"]), &stand, false);
    assert!(stand.actions().is_empty(), "{:?}", typed(&stand.actions()));
    assert_eq!(
        fs::read(world.state().join(Record::FILE)).expect("the record"),
        before,
        "a run that changed nothing leaves the record as it was"
    );
}

#[test]
fn no_status_command_that_makes_the_identity_runs_before_the_start() {
    let world = World::new();
    let host = world.with_everything();
    let state_reads = |call: &Call| {
        matches!(
            call,
            Call::StartupShow | Call::SkillStatus(_) | Call::AccountShow | Call::PowerShow
        )
    };
    // Every status command of the steps, the start step's power reading among them: where the
    // start step is skipped none runs, and where it runs none runs before it.
    let stand = Stand::new().with_identity(Environment::Absent);
    let results = execute(
        &host,
        &skipping(&["pair", "start"]),
        &stand,
        &mut Record::default(),
    );
    assert!(
        !stand.calls().iter().any(state_reads),
        "{:?}",
        stand.calls().iter().map(Call::retry).collect::<Vec<_>>()
    );
    // The account step, with no identity and no start in this run, runs no command, starts no
    // sign-in and says why.
    assert!(
        matches!(outcome(&results, Step::Account), Outcome::Blocked(_)),
        "{:?}",
        outcome(&results, Step::Account)
    );
    assert!(!stand.sign_in_started());
    let stand = Stand::new().with_identity(Environment::Absent);
    execute(&host, &skipping(&["pair"]), &stand, &mut Record::default());
    let calls = stand.calls();
    let restart = calls
        .iter()
        .position(|call| *call == Call::Restart)
        .expect("the start step runs");
    assert!(
        !calls[..restart].iter().any(state_reads),
        "{:?}",
        calls.iter().map(Call::retry).collect::<Vec<_>>()
    );
    // Where the identity cannot be read and this run starts no host, the steps that need it do
    // nothing and say that they could not read.
    let unreadable = || {
        Stand::new().with_identity(Environment::Unreadable(Shown::said(
            "the identity file is not readable",
        )))
    };
    let stand = unreadable();
    let results = execute(
        &host,
        &skipping(&["start", "pair"]),
        &stand,
        &mut Record::default(),
    );
    // The start choice could not read the identity; the step that needs the host says that it needs
    // one, where the host's state is not known.
    assert!(
        matches!(outcome(&results, Step::Startup), Outcome::CouldNotRead(_)),
        "{:?}",
        outcome(&results, Step::Startup)
    );
    assert!(
        matches!(outcome(&results, Step::Agents), Outcome::Blocked(_)),
        "{:?}",
        outcome(&results, Step::Agents)
    );
    assert!(
        !stand
            .actions()
            .iter()
            .any(|call| matches!(call, Call::StartupStandalone | Call::SkillInstall(_))),
        "{:?}",
        stand.actions()
    );
    // Where this run's start step holds, the step that needs the host goes by that result; the
    // choice of the start still says that it could not read.
    let stand = unreadable();
    let results = run_yes(&host, &stand);
    assert!(matches!(
        outcome(&results, Step::Startup),
        Outcome::CouldNotRead(_)
    ));
    assert!(matches!(outcome(&results, Step::Start), Outcome::Done));
    assert!(
        !stand.actions().contains(&Call::StartupStandalone),
        "{:?}",
        stand.actions()
    );
}

#[test]
fn a_status_that_cannot_be_read_changes_nothing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new()
        .unreadable("kr shell install")
        .unreadable("kr host startup --set standalone");
    let results = run_yes(&host, &stand);
    for step in [Step::Shell, Step::Startup] {
        let found = outcome(&results, step);
        assert!(
            matches!(found, Outcome::CouldNotRead(_)),
            "{}: {found:?}",
            step.id()
        );
    }
    assert!(
        !stand
            .actions()
            .iter()
            .any(|call| matches!(call, Call::ShellInstall | Call::StartupStandalone)),
        "{:?}",
        stand.actions()
    );
}

/// An answer that lacks what the step needs, or that says nothing at all, is no "nothing chosen":
/// the step says that it could not read and changes nothing, also under `--yes`.
#[test]
fn a_status_answer_that_lacks_a_needed_field_could_not_be_read_and_nothing_is_chosen() {
    let shell = "kr shell install";
    let startup = "kr host startup --set standalone";
    let agent = "kr skill install --agent claude-code --scope user";
    let cases: [(&str, Step, &[&'static str]); 3] = [
        (
            shell,
            Step::Shell,
            &[
                "{}",
                r#"{"shells":[{}]}"#,
                r#"{"shells":[{"entries":[{}]}]}"#,
            ],
        ),
        (
            startup,
            Step::Startup,
            &[
                "{}",
                r#"{"ok":true,"startup":{}}"#,
                r#"{"startup":{"controller":null}}"#,
                r#"{"startup":{"document_state":"loaded"}}"#,
                r#"{"startup":{"controller":null,"document_state":"invalid"}}"#,
                r#"{"startup":{"controller":null,"document_state":"unreadable"}}"#,
                r#"{"startup":{"controller":null,"document_state":"unknown_version"}}"#,
            ],
        ),
        (
            agent,
            Step::Agents,
            &[
                "{}",
                r#"{"ok":true}"#,
                r#"{"status":{"installed":false}}"#,
                r#"{"ok":true,"status":{}}"#,
                r#"{"ok":false,"status":{"agent":"codex","scope":"user","installed":false,"drift":[],"files":[]}}"#,
                r#"{"ok":false,"status":{"agent":"claude-code","scope":"project","installed":false,"drift":[],"files":[]}}"#,
                r#"{"ok":true,"status":{"agent":"claude-code","scope":"user","installed":false,"drift":[],"files":[]}}"#,
                r#"{"ok":true,"status":{"agent":"claude-code","scope":"user","installed":true,"drift":[],"files":[{"intact":false}]}}"#,
                r#"{"ok":false,"status":["claude-code","user",false,[],[]]}"#,
            ],
        ),
    ];
    for (retry, step, documents) in cases {
        for document in documents {
            let world = World::new();
            let host = world.with_everything();
            // The agents' scene is one in which no agent is completed by this run: the other
            // agent is connected already, so only the status that cannot be read stands.
            let stand = Stand::new().replying(retry, document);
            let stand = if step == Step::Agents {
                stand.already(&["codex"])
            } else {
                stand
            };
            let results = run_yes(&host, &stand);
            let found = outcome(&results, step);
            assert!(
                matches!(found, Outcome::CouldNotRead(_)),
                "{} with {document}: {found:?}",
                step.id()
            );
            // Nothing was changed by this run, and the words say exactly that. The agents' step
            // says only that sentence and no command: each agent's own line names its command.
            assert!(
                found.detail().is_some_and(|words| if step == Step::Agents {
                    words.as_str() == "nothing was changed"
                } else {
                    words.as_str().starts_with("nothing was changed")
                }),
                "{} with {document}: {found:?}",
                step.id()
            );
            let changed = stand.actions().iter().any(|call| match step {
                Step::Shell => matches!(call, Call::ShellInstall),
                Step::Startup => matches!(call, Call::StartupStandalone),
                _ => matches!(call, Call::SkillInstall(Agent::ClaudeCode)),
            });
            assert!(!changed, "{} with {document}", step.id());
        }
    }
}

#[test]
fn an_agent_connected_by_this_run_beside_one_whose_status_could_not_be_read_is_partly_done() {
    let world = World::new();
    let host = world.with_everything();
    // Claude Code's status cannot be read; Codex is not connected, so this run connects it.
    let stand = Stand::new().replying("kr skill install --agent claude-code --scope user", "{}");
    let mut record = Record::default();
    let results = execute(&host, &asking(), &stand, &mut record);
    let found = outcome(&results, Step::Agents);
    assert!(matches!(found, Outcome::PartlyDone(_)), "{found:?}");
    assert!(
        stand
            .actions()
            .iter()
            .any(|call| matches!(call, Call::SkillInstall(Agent::Codex))),
        "{:?}",
        stand.actions()
    );
    assert!(
        !stand
            .actions()
            .iter()
            .any(|call| matches!(call, Call::SkillInstall(Agent::ClaudeCode))),
        "{:?}",
        stand.actions()
    );
    // The step line says only its word: each agent's own line said the rest.
    assert!(found.detail().is_none(), "{found:?}");
    // The agent that this run connected is in the record, and the other's status command is in the
    // list.
    assert!(record.holds(Step::Agents));
    assert!(
        has_command(
            &next_commands(&results),
            "kr skill status --agent claude-code --scope user"
        ),
        "{:?}",
        next_commands(&results)
    );
}

#[test]
fn the_pairing_starts_at_once_with_the_phone_page_and_waits_for_no_enter() {
    let world = World::new();
    // The input has ended: a pairing that waited for an Enter would not start.
    let stand = Stand::new().at_the_end_of_input();
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(stand.asks(), 0, "the pairing asks for nothing");
    assert_eq!(stand.attached(), [Call::Pair]);
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Done));
    let said = stand.said();
    let page = said
        .iter()
        .position(|line| line == "Get the app on your phone: reach.kala.to/tester")
        .unwrap_or_else(|| panic!("the phone page is never said: {said:?}"));
    assert!(
        said.iter()
            .all(|line| !line.contains("Press Enter when the app")),
        "{said:?}"
    );
    let attached = index_of(&stand, "the pairing", |event| {
        matches!(event, Event::Attached(Call::Pair))
    });
    let page_event = index_of(
        &stand,
        "the phone page",
        |event| matches!(event, Event::Said(line) if line == "Get the app on your phone: reach.kala.to/tester"),
    );
    assert!(
        page_event < attached,
        "the page shows before the pairing starts ({page})"
    );
}

#[test]
fn the_pairing_runs_only_where_no_device_is_paired() {
    let world = World::new();
    let paired = Stand::new().holding("paired");
    let results = execute(
        &world.with_everything(),
        &asking(),
        &paired,
        &mut Record::default(),
    );
    assert!(paired.attached().is_empty(), "{:?}", paired.attached());
    assert!(matches!(
        outcome(&results, Step::Pair),
        Outcome::AlreadyDone
    ));
    assert!(
        paired
            .said()
            .iter()
            .all(|line| !line.contains("Get the app")),
        "{:?}",
        paired.said()
    );
    // The control: a revoked device is no paired device.
    let none = Stand::new();
    execute(
        &world.with_everything(),
        &asking(),
        &none,
        &mut Record::default(),
    );
    assert_eq!(none.attached(), [Call::Pair]);
}

#[test]
fn a_device_list_that_cannot_be_read_starts_no_pairing_and_the_step_is_not_done_yet() {
    let world = World::new();
    let stand = Stand::new().unreadable("kr device list");
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    // The first owner's invitation is never started on a guess.
    assert!(stand.attached().is_empty(), "{:?}", stand.attached());
    let pair = outcome(&results, Step::Pair);
    assert!(
        matches!(pair, Outcome::CouldNotRead(_)) && !pair.fails(),
        "{pair:?}"
    );
    let detail = pair.detail().expect("a detail").to_string();
    // The line says that no pairing was started and names the status command only: no `kr pair`
    // stands on the line or in the closing list.
    assert!(
        detail.contains("no pairing was started")
            && detail.contains("`kr device list`")
            && !detail.contains("kr pair"),
        "{detail}"
    );
    assert!(
        !has_command(&next_commands(&results), "kr pair"),
        "{:?}",
        next_commands(&results)
    );
}

#[test]
fn a_read_that_failed_shows_what_it_wrote_on_its_errors_where_a_step_says_it_could_not_read() {
    let world = World::new();
    let host = world.with_everything();
    // The shell's status, an agent's status and the pairing's own read after the start. The agent
    // beside the one whose status could not be read is connected by this run, so that step is
    // partly done and its line says only its word: each agent's own line said the rest.
    for (what, command, step, sentence) in [
        (
            "the shell",
            "kr shell install",
            Step::Shell,
            Some("nothing was changed"),
        ),
        (
            "an agent",
            "kr skill install --agent claude-code --scope user",
            Step::Agents,
            None,
        ),
        (
            "the pairing",
            "kr device list",
            Step::Pair,
            Some("no pairing was started"),
        ),
    ] {
        let stand = Stand::new().unreadable_saying(command, "kr: the read was refused\n");
        let results = execute(&host, &asking(), &stand, &mut Record::default());
        let found = outcome(&results, step);
        match sentence {
            Some(sentence) => {
                let detail = found.detail().expect("a detail").to_string();
                assert!(detail.contains(sentence), "{what}: {detail}");
            }
            None => assert!(
                matches!(found, Outcome::PartlyDone(_)) && found.detail().is_none(),
                "{what}: {found:?}"
            ),
        }
        let said = stand.said();
        assert_eq!(
            said.iter()
                .filter(|line| *line == "kr: the read was refused")
                .count(),
            1,
            "{what}: {said:?}"
        );
    }
    // The login item's status, on a desktop.
    let host = linux(&world, true, false);
    let stand = Stand::new().unreadable_saying("kr host login-item install", "kr: no login item\n");
    let results = execute(
        &host,
        &only(&[Step::Login], false),
        &stand,
        &mut Record::default(),
    );
    let detail = outcome(&results, Step::Login)
        .detail()
        .expect("a detail")
        .to_string();
    assert!(detail.contains("nothing was changed"), "{detail}");
    assert!(
        stand.said().iter().any(|line| line == "kr: no login item"),
        "{:?}",
        stand.said()
    );
    // A read that failed and wrote nothing on its errors shows no line of its own.
    let silent = Stand::new().unreadable("kr shell install");
    execute(
        &world.with_everything(),
        &asking(),
        &silent,
        &mut Record::default(),
    );
    assert!(
        silent.said().iter().all(|line| !line.starts_with("kr: ")),
        "{:?}",
        silent.said()
    );
}

#[test]
fn a_device_list_document_that_is_not_the_successful_list_starts_no_pairing() {
    // A document without the list, one of another shape, and one that says it failed: none reads
    // as 'no device is paired'.
    let documents = [
        "{}",
        r#"{"ok":true}"#,
        r#"{"ok":true,"items":[]}"#,
        r#"{"ok":true,"devices":[{}]}"#,
        // An entry that omits `grant_expired` is no evidence that the access stands.
        r#"{"ok":true,"devices":[{"revoked":false}]}"#,
        r#"{"ok":false,"devices":[]}"#,
        "[]",
        // The writer prints an object with entries that are objects: a sequence in place of the
        // document, and entries that are sequences or plain values, are not its list.
        "[true,[]]",
        r#"{"ok":true,"devices":[[true]]}"#,
        r#"{"ok":true,"devices":[true]}"#,
        // A sequence with one value for each member of an entry, in the order of the entry's
        // members: a derived reader would take it for a device that is revoked or one that stands.
        r#"{"ok":true,"devices":[[true,false]]}"#,
        r#"{"ok":true,"devices":[[false,false]]}"#,
    ];
    for document in documents {
        let world = World::new();
        let stand = Stand::new().replying("kr device list", document);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        assert!(
            stand.attached().is_empty(),
            "{document}: {:?}",
            stand.attached()
        );
        let pair = outcome(&results, Step::Pair);
        // A step that says nothing has no detail: the assertion fails on it, in this body.
        let detail = pair.detail().map(ToString::to_string).unwrap_or_default();
        assert!(
            matches!(pair, Outcome::CouldNotRead(_))
                && !pair.fails()
                && detail.contains("no pairing was started"),
            "{document}: {pair:?}"
        );
    }
}

#[test]
fn a_second_run_with_the_real_shape_of_the_shell_status_changes_nothing() {
    let world = World::new();
    let host = world.with_everything();
    // The entry is installed already, and the stand-in's status says so in the shape of the real
    // document: in `entries`, each with `installed`. The second run's claim is the whole case.
    let stand = Stand::new().already(&["shell"]);
    let second = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(
        matches!(outcome(&second, Step::Shell), Outcome::AlreadyDone),
        "{:?}",
        outcome(&second, Step::Shell)
    );
    assert!(
        !stand.calls().contains(&Call::ShellInstall),
        "a second run installs nothing"
    );
    assert!(
        stand.reads().contains(&Call::ShellStatus),
        "the second run reads the status and does no more"
    );
}

/// The lines that the stand-in was shown before its first prompt.
fn said_up_to_the_first_prompt(stand: &Stand) -> Vec<String> {
    let events = stand.events.borrow();
    let prompt = events
        .iter()
        .position(|event| matches!(event, Event::Asked(_)))
        .expect("the opening asks");
    events[..prompt]
        .iter()
        .filter_map(|event| match event {
            Event::Said(line) => Some(line.clone()),
            _ => None,
        })
        .collect()
}

/// A record that holds the work of these steps, as the record of an earlier run does.
fn record_of(steps: &[&str]) -> Record {
    Record {
        version: Record::VERSION,
        steps: steps
            .iter()
            .map(|step| ((*step).to_owned(), "done".to_owned()))
            .collect(),
        path_files: Vec::new(),
    }
}

#[test]
fn the_opening_runs_no_command_and_reads_no_record() {
    let world = World::new();
    let host = world.with_everything();
    // A record that cannot be used is told at once where the opening reads it.
    fs::write(world.state().join("setup.json"), "this is not a record").expect("a record");
    let stand = Stand::new().at_the_end_of_input();
    let completion = run_steps(&host, &asking(), &stand, false);
    assert!(matches!(completion, Completion::Done));
    assert_eq!(stand.asks(), 1, "the opening asks once");
    assert!(
        stand.calls().is_empty(),
        "the opening runs no command of kr: {:?}",
        typed(&stand.calls())
    );
    let said = said_up_to_the_first_prompt(&stand);
    assert!(
        !said.is_empty()
            && said.iter().all(|line| line.starts_with("  - ")
                || line.ends_with(':')
                || line.starts_with("It skips")),
        "the opening holds the list alone, with no note of a record: {said:?}"
    );
    assert_eq!(
        fs::read_to_string(world.state().join("setup.json")).expect("the record"),
        "this is not a record",
        "a stop at the opening leaves the record as it was"
    );
}

#[test]
fn the_opening_names_the_stay_awake_for_a_computer_with_a_battery_and_for_one_without() {
    let world = World::new();
    let mut host = world.with_everything();
    host.macos = true;
    host.machine = Machine {
        battery: true,
        desktop: true,
        remote: false,
        uid: 1000,
    };
    let stand = Stand::new().at_the_end_of_input();
    let _completion = run_steps(&host, &asking(), &stand, false);
    let said = said_up_to_the_first_prompt(&stand);
    assert!(
        said.contains(
            &"  - keep this computer awake while an agent works (mains power only)".to_owned()
        ),
        "{said:?}"
    );
    let world = World::new();
    let host = linux(&world, true, false);
    let stand = Stand::new().at_the_end_of_input();
    let _completion = run_steps(&host, &asking(), &stand, false);
    let said = said_up_to_the_first_prompt(&stand);
    assert!(
        said.contains(&"  - keep this computer awake while an agent works".to_owned()),
        "a computer with no battery is kept awake too: {said:?}"
    );
}

#[test]
fn a_computer_with_no_battery_is_kept_awake_where_no_power_setting_is_declared() {
    let world = World::new();
    let host = linux(&world, false, false);
    let stand = Stand::new().holding("daemon");
    let results = execute(
        &host,
        &only(&[Step::Power], false),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(
        outcome(&results, Step::Power).word(),
        "done",
        "{:?}",
        outcome(&results, Step::Power)
    );
    assert_eq!(stand.actions(), [Call::PowerMains]);
}

#[test]
fn a_power_value_that_the_person_declared_is_kept_and_only_mains_only_is_done_already() {
    for (fact, word) in [
        ("power", "already done"),
        ("power-battery", "kept"),
        ("power-off", "kept"),
    ] {
        for battery in [true, false] {
            let world = World::new();
            let host = linux(&world, true, battery);
            let stand = Stand::new().holding("daemon").holding(fact);
            let results = execute(
                &host,
                &only(&[Step::Power], false),
                &stand,
                &mut Record::default(),
            );
            assert_eq!(
                outcome(&results, Step::Power).word(),
                word,
                "{fact}, battery {battery}"
            );
            assert!(!stand.calls().contains(&Call::PowerMains), "{fact}");
        }
    }
}

#[test]
fn lingering_unknown_and_a_null_boot_definition_are_unread_and_never_left_off() {
    // Lingering reads `unknown` where the system does not say: the earlier run's record of it is no
    // evidence that the person turned it off.
    let world = World::new();
    let host = linux(&world, false, false);
    let stand = Stand::new()
        .holding("keys-directory")
        .holding("boot")
        .replying(
            "kr host linger --enable",
            r#"{"ok":true,"linger":"unknown","recorded":false}"#,
        );
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut record_of(&["boot", "linger"]),
    );
    // The pair is one decision on two reads: the read that failed ends the pair, and neither half
    // changes.
    assert_eq!(
        outcome(&results, Step::Boot).word(),
        "could not read",
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert_ne!(outcome(&results, Step::Linger).word(), "left off");
    assert!(
        !stand.calls().contains(&Call::LingerEnable) && !stand.calls().contains(&Call::StartupBoot),
        "{:?}",
        typed(&stand.calls())
    );
    // The boot half is not made yet: an unread lingering changes nothing of it either.
    let stand = Stand::new().holding("keys-directory").replying(
        "kr host linger --enable",
        r#"{"ok":true,"linger":"unknown","recorded":false}"#,
    );
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(
        outcome(&results, Step::Boot).word(),
        "could not read",
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert!(
        !stand.calls().contains(&Call::StartupBoot) && !stand.calls().contains(&Call::LingerEnable),
        "an unread lingering leaves the boot half unmade: {:?}",
        typed(&stand.calls())
    );
    // A boot definition that is null, with the reason that it could not be established.
    let world = World::new();
    let host = linux(&world, false, false);
    let stand = Stand::new().holding("keys-directory").replying(
        "kr host startup --set standalone",
        r#"{"ok":true,"environment_id":"x","startup":{"controller":"standalone","source":"host_configuration","document":"/x","document_state":"loaded","revision":"1","boot_start":{"keys":"directory"},"definition":null,"definition_unestablished":"the unit could not be established"}}"#,
    );
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut record_of(&["boot"]),
    );
    assert_eq!(
        outcome(&results, Step::Boot).word(),
        "could not read",
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert!(
        !stand.calls().contains(&Call::StartupBoot) && !stand.calls().contains(&Call::LingerEnable),
        "{:?}",
        typed(&stand.calls())
    );
}

#[test]
fn a_boot_start_that_the_manager_was_not_asked_about_or_whose_keys_moved_is_not_done() {
    let world = World::new();
    let host = linux(&world, false, false);
    let enabled = r#""boot_enabled":true,"boot_enabled_unread":null"#;
    let unread = r#""boot_enabled":null,"boot_enabled_unread":"systemctl did not answer""#;
    let moved = (r#""boot_keys_moved":false"#, r#""boot_keys_moved":true"#);
    // The service manager did not answer: `boot_enabled` is null, and the reason stands beside it.
    let stand = Stand::new().holding("keys-directory").replying(
        "kr host startup --set standalone",
        with_the_member(
            written_startup(
                "standalone",
                Some(("directory", Manager::Answers)),
                "matches",
                true,
            ),
            enabled,
            unread,
        ),
    );
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(
        outcome(&results, Step::Boot).word(),
        "could not read",
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert!(!stand.calls().contains(&Call::StartupBoot));
    // The record of the host's keys no longer names the owner-only directory.
    let keyring = written_startup(
        "standalone",
        Some(("keyring", Manager::NotAsked)),
        "matches",
        true,
    );
    let stand = Stand::new().holding("keys-directory").replying(
        "kr host startup --set standalone",
        with_the_member(keyring, moved.0, moved.1),
    );
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(
        outcome(&results, Step::Boot).word(),
        "not done yet",
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert!(
        !stand.calls().contains(&Call::StartupBoot),
        "no boot start is made that cannot cure it"
    );
    // Moved keys are read before the manager's word: a manager that did not answer does not turn
    // them into 'could not read'.
    let stand = Stand::new().holding("keys-directory").replying(
        "kr host startup --set standalone",
        with_the_member(with_the_member(keyring, enabled, unread), moved.0, moved.1),
    );
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(
        outcome(&results, Step::Boot).word(),
        "not done yet",
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert!(!stand.calls().contains(&Call::StartupBoot));
}

#[test]
fn a_boot_start_whose_keys_moved_names_the_plain_install_only_beside_a_file_that_was_not_changed() {
    let world = World::new();
    let plain = "the record of the host's keys no longer names the owner-only directory, so the unit cannot open them at boot; `kr host startup --set service` takes the boot start back";
    let by_hand = "the record of the host's keys no longer names the owner-only directory, so the unit cannot open them at boot, and the unit's file was changed by hand; `kr host startup` says how the start stands";
    for (state, words, command) in [
        ("matches", plain, "kr host startup --set service"),
        ("outdated", plain, "kr host startup --set service"),
        ("missing", plain, "kr host startup --set service"),
        ("changed", by_hand, "kr host startup"),
    ] {
        let document: &'static str = Box::leak(
            format!(
                r#"{{"ok":true,"environment_id":"x","startup":{{"controller":"standalone","source":"host_configuration","document":"/x","document_state":"loaded","revision":"1","boot_start":{{"keys":"keyring"}},"definition":{{"state":"{state}","boot":true,"boot_enabled":true,"boot_keys_moved":true}}}}}}"#
            )
            .into_boxed_str(),
        );
        let stand = Stand::new()
            .holding("keys-directory")
            .replying("kr host startup --set standalone", document);
        let results = execute(
            &linux(&world, false, false),
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let boot = outcome(&results, Step::Boot);
        let Outcome::Pending(found) = boot else {
            panic!("{state}: {boot:?}");
        };
        assert_eq!(found.said(), words, "{state}");
        assert_eq!(next_commands(&results), [command], "{state}");
        assert!(!stand.calls().contains(&Call::StartupBoot), "{state}");
    }
}

#[test]
fn a_failed_power_read_after_a_start_changes_nothing_and_says_that_it_could_not_read() {
    let world = World::new();
    let host = linux(&world, false, true);
    let stand = Stand::new()
        .with_identity(Environment::Absent)
        .unreadable_saying("kr host power", "no access to the daemon");
    let results = execute(
        &host,
        &only(&[Step::Start, Step::Power], false),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(outcome(&results, Step::Start).word(), "done");
    assert_eq!(
        outcome(&results, Step::Power).word(),
        "could not read",
        "{:?}",
        outcome(&results, Step::Power)
    );
    assert!(!stand.calls().contains(&Call::PowerMains));
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("no access to the daemon")),
        "{:?}",
        stand.said()
    );
}

/// A step that an earlier setup made and that is off now says so and makes nothing again, and the
/// run does not fail. That a left-off step never takes 'ready' away is the closing's own case in
/// the library (`only_a_step_that_is_not_done_or_could_not_read_takes_ready_away`): the closing
/// words go to the process's output, which a stand-in cannot read.
#[test]
fn a_left_off_step_prints_its_line_and_makes_nothing_again() {
    let world = World::new();
    let host = linux(&world, true, false);
    an_earlier_run_did(&world, &["login"]);
    let stand = Stand::new();
    let completion = run_steps(&host, &only(&[Step::Login], false), &stand, false);
    assert!(matches!(completion, Completion::Done));
    let said = stand.said();
    assert!(
        said.contains(
            &"Start the host when you sign in: left off: it was set up before and is off now. Run `kr host login-item install` to set it up again"
                .to_owned()
        ),
        "{said:?}"
    );
    assert!(
        !stand.calls().contains(&Call::LoginItemInstall),
        "a step that was left off is not made again"
    );
}

#[test]
fn the_login_item_follows_the_words_of_its_writer_state_by_state() {
    // Where an install cures the state, the step runs it; where the writer says that it changes
    // nothing, the step ends not done and names the status command.
    for (state, installs) in [
        ("unrecorded", true),
        ("changed", false),
        ("foreign", false),
        ("outdated", false),
        ("elsewhere", false),
    ] {
        let world = World::new();
        let host = linux(&world, true, false);
        let document: &'static str =
            Box::leak(format!(r#"{{"state":"{state}"}}"#).into_boxed_str());
        let stand = Stand::new().replying("kr host login-item install", document);
        let results = execute(
            &host,
            &only(&[Step::Login], false),
            &stand,
            &mut Record::default(),
        );
        assert_eq!(
            stand.calls().contains(&Call::LoginItemInstall),
            installs,
            "{state}: {:?}",
            typed(&stand.calls())
        );
        if !installs {
            let Outcome::Pending(words) = outcome(&results, Step::Login) else {
                panic!("{state}: {:?}", outcome(&results, Step::Login));
            };
            assert!(
                words.said().contains("kr host login-item status"),
                "{state}: {words:?}"
            );
            // The writer makes no promise about the remedy of `elsewhere`: the line names the
            // status command alone.
            if state == "elsewhere" {
                assert_eq!(
                    words.said(),
                    "the recorded login item is elsewhere. Run `kr host login-item status`"
                );
            }
        }
    }
}

#[test]
fn a_step_that_needs_the_host_says_one_short_line_and_runs_no_status_where_none_runs() {
    let world = World::new();
    let host = world.with_everything();
    // The same line after a skipped start with no identity, where the identity cannot be read,
    // and after a start that failed (it is not known whether a daemon runs): the closing gives the
    // command once, and no line names an action command.
    let runs = [
        (
            "a skipped start with no identity",
            Stand::new().with_identity(Environment::Absent),
        ),
        (
            "an identity that cannot be read",
            Stand::new().with_identity(Environment::Unreadable(Shown::said("no access"))),
        ),
    ];
    for (what, stand) in runs {
        for step in [Step::Agents, Step::Pair] {
            let results = execute(&host, &only(&[step], false), &stand, &mut Record::default());
            let Outcome::Blocked(words) = outcome(&results, step) else {
                panic!("{what}: {:?}", outcome(&results, step));
            };
            assert_eq!(words.said(), "it needs a running host", "{what}");
            assert!(
                stand.calls().is_empty() && stand.attached().is_empty(),
                "{what}: no device list is read, no pairing starts and no status runs: {:?}",
                typed(&stand.calls())
            );
        }
    }
    // After a failed start both steps say the same line, and neither says that the host has not
    // started.
    let stand = Stand::new().failing("kr host restart");
    let results = execute(
        &host,
        &only(&[Step::Start, Step::Agents, Step::Pair], false),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(outcome(&results, Step::Start).word(), "failed");
    for step in [Step::Agents, Step::Pair] {
        let Outcome::Blocked(words) = outcome(&results, step) else {
            panic!("{:?}", outcome(&results, step));
        };
        assert_eq!(words.said(), "it needs a running host");
    }
    assert!(!stand.calls().contains(&Call::DeviceList));
    assert!(stand.attached().is_empty());
}

#[test]
fn a_paired_phone_whose_access_has_ended_is_not_paired_and_starts_no_pairing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().holding("daemon").replying(
        "kr device list",
        r#"{"ok":true,"devices":[{"revoked":false,"grant_expired":true}]}"#,
    );
    let results = execute(
        &host,
        &only(&[Step::Pair], false),
        &stand,
        &mut Record::default(),
    );
    let Outcome::Pending(words) = outcome(&results, Step::Pair) else {
        panic!("{:?}", outcome(&results, Step::Pair));
    };
    let words = words.said();
    assert!(
        words.contains("a paired phone's access has ended") && words.contains("kr pair"),
        "{words}"
    );
    assert!(stand.attached().is_empty(), "no pairing starts by itself");
}

#[test]
fn the_path_after_a_change_of_shell_is_new_work_and_a_file_that_the_record_names_is_left_off() {
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    // The record names the file of the earlier shell: the files of this shell are new work.
    let mut record = record_of(&["path"]);
    record.path_files = vec![world.zshrc()];
    let stand = Stand::new();
    let results = execute(&host, &only(&[Step::Path], false), &stand, &mut record);
    assert_eq!(
        outcome(&results, Step::Path).word(),
        "done",
        "{:?}",
        outcome(&results, Step::Path)
    );
    // The case reads the block in each file of the new shell: the run wrote one block in each, and
    // the record names them beside the file of the earlier shell.
    let Choice::Files(new_files) = path::choose(&host.layout, host.shell.as_deref(), host.macos)
    else {
        panic!("a shell with files");
    };
    for profile in &new_files {
        let text = fs::read_to_string(&profile.file).unwrap_or_default();
        assert_eq!(
            count(&text, path::BEGIN),
            1,
            "{} holds the block once: {text}",
            profile.file.display()
        );
        assert!(
            record.path_files.contains(&profile.file),
            "the record names {}: {:?}",
            profile.file.display(),
            record.path_files
        );
    }
    assert!(
        record.path_files.contains(&world.zshrc()),
        "the file of the earlier shell stays in the record: {:?}",
        record.path_files
    );
    // The record names the files of this shell, and the block is gone from them now: left off.
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    let Choice::Files(files) = path::choose(&host.layout, host.shell.as_deref(), host.macos) else {
        panic!("a shell with files");
    };
    let mut record = record_of(&["path"]);
    record.path_files = files.iter().map(|profile| profile.file.clone()).collect();
    let results = execute(
        &host,
        &only(&[Step::Path], false),
        &Stand::new(),
        &mut record,
    );
    assert_eq!(
        outcome(&results, Step::Path).word(),
        "left off",
        "{:?}",
        outcome(&results, Step::Path)
    );
    for profile in &files {
        assert!(
            !profile.file.exists(),
            "nothing is written over a left-off path"
        );
    }
}

#[test]
fn a_run_that_found_everything_done_asks_once_writes_nothing_and_starts_no_notice() {
    let world = World::new();
    let host = world.with_everything();
    let profile = zshrc_profile(&world);
    add_block(&profile, &world.home(), &host.kr_directory).expect("the block");
    an_earlier_run_did(&world, &["network"]);
    let before = fs::read(world.state().join("setup.json")).expect("the record");
    let stand = Stand::new()
        .already(&[
            "shell",
            "startup",
            "claude-code",
            "codex",
            "daemon",
            "signed-in",
            "keys-keyring",
            "power",
        ])
        .holding("paired");
    let run = run_course(&host, &asking(), &stand, false);
    assert_eq!(stand.asks(), 1, "the list is fixed, so the run asks once");
    assert!(
        stand.actions().is_empty() && stand.attached().is_empty(),
        "{:?} {:?}",
        stand.actions(),
        stand.attached()
    );
    assert!(!run.took_a_step, "every step found its work done");
    assert_eq!(
        fs::read(world.state().join("setup.json")).expect("the record"),
        before,
        "a run that found everything done writes nothing"
    );
}

/// `kr host startup --json` where the person chose a service start.
const SERVICE_CHOSEN: &str = r#"{"ok":true,"environment_id":"x","startup":{"controller":"service","source":"host_configuration","document":"/x","document_state":"loaded","revision":"1","definition":{"state":"matches","boot":false}}}"#;

/// How the user service manager appears in the boot choice's part of `kr host startup --json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Manager {
    /// A manager answers.
    Answers,
    /// No manager answers: the tool is not installed, or no manager runs.
    Absent,
    /// The tool was asked and gave no answer in time.
    Unread,
    /// The choice is not offered, because the keys are not in the owner-only directory: the writer
    /// asks no manager and says null, with no reason beside it.
    NotAsked,
}

/// `kr host startup --json` as the writer prints it, in the shapes that it can print. `boot_start`
/// is the part that the writer prints on Linux only: where the keys are and how the manager
/// answers. `state` is the writer's word for the definition's file; `boot` is whether the record
/// that the definition belongs to carries the boot choice.
///
/// The writer prints the words `earlier`, `unrecorded` and `foreign` only where the record has no
/// boot section, and prints `boot`, `boot_enabled`, `boot_enabled_unread` and `boot_keys_moved`
/// only beside a boot section. It prints `unrecorded` and `foreign` only where a service start is
/// selected, since with neither a record nor that selection it has no definition to inspect. A
/// shape that it cannot print stops the case that asks for it.
fn written_startup(
    controller: &str,
    boot_start: Option<(&str, Manager)>,
    state: &str,
    boot: bool,
) -> &'static str {
    assert!(
        !boot || !matches!(state, "earlier" | "unrecorded" | "foreign"),
        "the writer prints no boot section beside {state}"
    );
    assert!(
        controller == "service" || !matches!(state, "unrecorded" | "foreign"),
        "the writer prints {state} only where a service start is chosen"
    );
    let boot_start = boot_start.map_or_else(String::new, |(keys, manager)| {
        let (manager, unread) = match manager {
            Manager::Answers => ("true", "null"),
            Manager::Absent => ("false", "null"),
            Manager::Unread => ("null", r#""systemctl did not answer within 10 seconds""#),
            Manager::NotAsked => ("null", "null"),
        };
        format!(
            r#","boot_start":{{"keys":"{keys}","offered":{},"manager":{manager},"manager_unread":{unread}}}"#,
            keys == "directory"
        )
    });
    let recorded = !matches!(state, "unrecorded" | "foreign");
    let boot = if boot {
        r#","boot":true,"boot_enabled":true,"boot_enabled_unread":null,"boot_keys_moved":false"#
    } else {
        ""
    };
    Box::leak(
        format!(
            r#"{{"ok":true,"environment_id":"x","startup":{{"controller":"{controller}","source":"host_configuration","document":"/x","document_state":"loaded","revision":"1"{boot_start},"definition":{{"state":"{state}","recorded":{recorded}{boot}}}}}}}"#
        )
        .into_boxed_str(),
    )
}

/// `document` with its first `from` written as `to`; a document that holds no `from` stops the case.
fn with_the_member(document: &str, from: &str, to: &str) -> &'static str {
    assert!(document.contains(from), "{document} holds no {from}");
    Box::leak(document.replacen(from, to, 1).into_boxed_str())
}

/// `kr host startup --json` where a service start is chosen and the definition's file is missing
/// with no record of it: the writer prints `missing` beside `recorded` false there, with no boot
/// section.
fn written_startup_missing_with_no_record(boot_start: Option<(&str, Manager)>) -> &'static str {
    with_the_member(
        written_startup("service", boot_start, "missing", false),
        r#""recorded":true"#,
        r#""recorded":false"#,
    )
}

/// `kr host startup --json` where the person chose a service start whose definition's file is in
/// the writer's word `state`: on Linux with the keys in `keys` (the manager answers where they are
/// in the owner-only directory), and on a Mac, which has no boot choice, with none.
fn service_chosen_with_the_definition_in(state: &str, keys: Option<&str>) -> &'static str {
    written_startup(
        "service",
        keys.map(|keys| {
            let manager = if keys == "directory" {
                Manager::Answers
            } else {
                Manager::NotAsked
            };
            (keys, manager)
        }),
        state,
        false,
    )
}

#[test]
fn on_a_mac_a_service_start_whose_definition_is_not_right_is_not_done_yet_and_is_listed() {
    let world = World::new();
    // On a Mac no later step of the run owns the definition: the login item reads its own document
    // and runs its own install. The start choice ends 'not done yet' with the one command, which
    // stands in the closing list, so the run does not end as ready.
    for word in ["missing", "changed", "foreign", "outdated", "unrecorded"] {
        let mut mac = linux(&world, true, false);
        mac.macos = true;
        let stand = Stand::new().replying(
            "kr host startup --set standalone",
            service_chosen_with_the_definition_in(word, None),
        );
        let results = execute(
            &mac,
            &only(
                &[Step::Startup, Step::Login, Step::Boot, Step::Linger],
                false,
            ),
            &stand,
            &mut Record::default(),
        );
        let found = outcome(&results, Step::Startup);
        assert!(matches!(found, Outcome::Pending(_)), "{word}: {found:?}");
        assert!(found.unfinished(), "{word}");
        assert!(
            !stand.actions().contains(&Call::StartupStandalone),
            "{word}: {:?}",
            stand.actions()
        );
        assert!(
            has_command(&next_commands(&results), "kr host startup"),
            "{word}: {:?}",
            next_commands(&results)
        );
    }
}

#[test]
fn a_service_start_whose_definition_is_not_right_never_reads_as_already_done() {
    let world = World::new();
    // Each word of the writer that is not `matches`, and a word that this kr does not know: the
    // start choice makes no install of its own, and the run does not end as ready.
    for word in [
        "missing",
        "changed",
        "foreign",
        "outdated",
        "earlier",
        "unrecorded",
        "a-word-that-is-not-known",
    ] {
        // No later step of the run owns the definition: not done yet, with the one command; an
        // unknown word is 'could not read'.
        let stand = Stand::new().replying(
            "kr host startup --set standalone",
            service_chosen_with_the_definition_in(word, None),
        );
        let results = execute(
            &world.with_everything(),
            &only(&[Step::Startup], false),
            &stand,
            &mut Record::default(),
        );
        let found = outcome(&results, Step::Startup);
        if word == "a-word-that-is-not-known" {
            assert!(
                matches!(found, Outcome::CouldNotRead(_)),
                "{word}: {found:?}"
            );
        } else {
            assert!(matches!(found, Outcome::Pending(_)), "{word}: {found:?}");
        }
        assert!(
            !stand.actions().contains(&Call::StartupStandalone),
            "{word}: no install of its own: {:?}",
            stand.actions()
        );
        assert_eq!(next_commands(&results), ["kr host startup"], "{word}");
        // The boot pair of the run owns the definition where the keys are in the owner-only
        // directory and a manager answers: the start choice leaves the result to it, and the pair
        // either cures the word or says what to do.
        if word != "a-word-that-is-not-known" {
            let stand = Stand::new().replying(
                "kr host startup --set standalone",
                service_chosen_with_the_definition_in(word, Some("directory")),
            );
            let results = execute(
                &linux(&world, false, false),
                &only(&[Step::Startup, Step::Boot, Step::Linger], false),
                &stand,
                &mut Record::default(),
            );
            let found = outcome(&results, Step::Startup);
            assert!(matches!(found, Outcome::LeftToBoot), "{word}: {found:?}");
            assert!(
                !stand.actions().contains(&Call::StartupStandalone),
                "{word}: {:?}",
                stand.actions()
            );
            let cured = matches!(word, "missing" | "outdated" | "earlier");
            assert_eq!(
                stand.actions().contains(&Call::StartupBoot),
                cured,
                "{word}: {:?}",
                stand.actions()
            );
            let expected: &[&str] = if cured {
                &[]
            } else {
                &["kr host startup --set service --boot", "kr host startup"]
            };
            assert_eq!(next_commands(&results), expected, "{word}");
        }
    }
}

#[test]
fn a_definition_that_no_step_reports_is_a_mark_that_ends_the_run_not_ready_with_the_startup_command_once()
 {
    let world = World::new();
    let enabled = written_startup(
        "service",
        Some(("directory", Manager::Answers)),
        "changed",
        true,
    );
    let disabled: &'static str = Box::leak(
        enabled
            .replace(r#""boot_enabled":true"#, r#""boot_enabled":false"#)
            .into_boxed_str(),
    );
    let on = r#"{"ok":true,"linger":"on","recorded":true}"#;
    let off = r#"{"ok":true,"linger":"off","recorded":true}"#;
    let scenes = [
        (
            "the boot step reports the definition",
            [Some(enabled), Some(enabled)],
            [Some(on), Some(on)],
            false,
            true,
        ),
        (
            "the unit is disabled between the two reads",
            [Some(enabled), Some(disabled)],
            [Some(on), Some(on)],
            true,
            true,
        ),
        (
            "lingering is turned off between the two reads",
            [Some(enabled), Some(enabled)],
            [Some(on), Some(off)],
            true,
            false,
        ),
        (
            "the boot step cannot read lingering",
            [Some(enabled), Some(enabled)],
            [Some(on), None],
            true,
            false,
        ),
    ];
    for (name, start, linger, stands, says) in scenes {
        let stand = Stand::new()
            .answering_in_turn("kr host startup --set standalone", &start)
            .answering_in_turn("kr host linger --enable", &linger);
        let results = execute(
            &linux(&world, false, false),
            &only(&[Step::Startup, Step::Boot, Step::Linger], false),
            &stand,
            &mut record_of(&["boot", "linger"]),
        );
        let found = outcome(&results, Step::Startup);
        assert!(matches!(found, Outcome::LeftToBoot), "{name}: {found:?}");
        assert!(
            !stand.actions().contains(&Call::StartupBoot),
            "{name}: {:?}",
            stand.actions()
        );
        assert!(stand.past_the_answers().is_empty(), "{name}");
        // The boot step says the file's words on a line of its own, by hand or left off: the case
        // reads the line.
        let boot_says_the_file = stand.said().iter().any(|line| {
            line.starts_with(&format!("{}: ", Step::Boot.title()))
                && line.contains("service definition")
        });
        assert_eq!(boot_says_the_file, says, "{name}: {:?}", stand.said());
        assert_eq!(definition_unreported(&results), stands, "{name}");
        let list = next_commands(&results);
        let startup = list.iter().filter(|one| *one == "kr host startup").count();
        assert_eq!(startup, 1, "{name}: {list:?}");
        if stands {
            assert_eq!(list[0], "kr host startup", "{name}: {list:?}");
        }
    }
}

#[test]
fn a_start_choice_that_cannot_read_lingering_reports_the_definition_itself() {
    let world = World::new();
    let outdated = written_startup(
        "service",
        Some(("directory", Manager::Answers)),
        "outdated",
        false,
    );
    let on = r#"{"ok":true,"linger":"on","recorded":true}"#;
    for (name, linger, installs) in [
        ("the start choice cannot read it", [None, Some(on)], true),
        ("neither step can read it", [None, None], false),
    ] {
        let stand = Stand::new()
            .answering_then_repeating("kr host startup --set standalone", &[Some(outdated)])
            .answering_then_repeating("kr host linger --enable", &linger);
        let results = execute(
            &linux(&world, false, false),
            &only(&[Step::Startup, Step::Boot, Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let start = outcome(&results, Step::Startup);
        assert!(matches!(start, Outcome::Pending(_)), "{name}: {start:?}");
        assert_eq!(
            start.detail().map(ToString::to_string).as_deref(),
            Some("the service definition needs a fix. Run `kr host startup` to see why"),
            "{name}"
        );
        assert_eq!(
            stand.actions().contains(&Call::StartupBoot),
            installs,
            "{name}: {:?}",
            stand.actions()
        );
        assert!(
            matches!(
                outcome(&results, Step::Boot),
                Outcome::Done | Outcome::CouldNotRead(_)
            ),
            "{name}: {results:?}"
        );
        assert!(!definition_unreported(&results), "{name}");
        let list = next_commands(&results);
        assert_eq!(
            list.iter().filter(|one| *one == "kr host startup").count(),
            1,
            "{name}: {list:?}"
        );
    }
}

#[test]
fn lingering_that_was_turned_off_after_the_boot_step_read_it_is_left_off_and_not_turned_on() {
    let world = World::new();
    let on = r#"{"ok":true,"linger":"on","recorded":true}"#;
    let off = r#"{"ok":true,"linger":"off","recorded":true}"#;
    for (name, earlier, enabled) in [
        ("the record holds lingering", &["boot", "linger"][..], false),
        ("the record holds the boot start only", &["boot"][..], true),
    ] {
        let stand = Stand::new()
            .holding("keys-directory")
            .holding("boot")
            .answering_in_turn("kr host linger --enable", &[Some(on), Some(off)]);
        let results = execute(
            &linux(&world, false, false),
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut record_of(earlier),
        );
        assert!(
            matches!(outcome(&results, Step::Boot), Outcome::AlreadyDone),
            "{name}: {results:?}"
        );
        assert!(stand.past_the_answers().is_empty(), "{name}");
        assert_eq!(
            stand.actions().contains(&Call::LingerEnable),
            enabled,
            "{name}: {:?}",
            stand.actions()
        );
        let linger = outcome(&results, Step::Linger);
        assert_eq!(
            matches!(linger, Outcome::LeftOff(_)),
            !enabled,
            "{name}: {linger:?}"
        );
        let said = stand.said();
        assert_eq!(
            said.iter()
                .filter(|line| line.starts_with(&format!("{}: left off", Step::Linger.title())))
                .count(),
            usize::from(!enabled),
            "{name}: {said:?}"
        );
        assert!(next_commands(&results).is_empty(), "{name}");
    }
}

#[test]
fn keys_in_the_keyring_beside_a_recorded_boot_start_name_no_boot_command() {
    let world = World::new();
    for (name, earlier, on, left_off) in [
        (
            "both halves, lingering off",
            &["boot", "linger"][..],
            false,
            true,
        ),
        (
            "both halves, lingering on",
            &["boot", "linger"][..],
            true,
            false,
        ),
        ("the boot half only", &["boot"][..], false, false),
    ] {
        let mut stand = Stand::new().holding("keys-keyring");
        if on {
            stand = stand.holding("linger");
        }
        let results = execute(
            &linux(&world, false, false),
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut record_of(earlier),
        );
        let boot = outcome(&results, Step::Boot);
        assert_eq!(
            matches!(boot, Outcome::LeftOff(_)),
            left_off,
            "{name}: {boot:?}"
        );
        assert_eq!(
            matches!(boot, Outcome::NotNeeded),
            !left_off,
            "{name}: {boot:?}"
        );
        for (step, found) in &results {
            let words = found.detail().map(ToString::to_string).unwrap_or_default();
            assert!(!words.contains("--boot"), "{name}: {step:?}: {words}");
        }
        for line in stand.said() {
            assert!(!line.contains("--boot"), "{name}: {line}");
        }
        assert!(
            !stand.actions().contains(&Call::StartupBoot),
            "{name}: {:?}",
            stand.actions()
        );
        assert!(next_commands(&results).is_empty(), "{name}");
    }
}

#[test]
fn a_boot_start_that_is_on_beside_each_file_word_and_each_record_is_reported_by_one_step() {
    let world = World::new();
    for word in ["changed", "missing", "outdated"] {
        let document =
            written_startup("service", Some(("directory", Manager::Answers)), word, true);
        for earlier in [
            &[][..],
            &["boot", "linger"][..],
            &["boot"][..],
            &["linger"][..],
        ] {
            for on in [false, true] {
                let name = format!("{word} / record {earlier:?} / lingering on {on}");
                let mut stand = Stand::new().replying("kr host startup --set standalone", document);
                if on {
                    stand = stand.holding("linger");
                }
                let results = execute(
                    &linux(&world, false, false),
                    &only(&[Step::Startup, Step::Boot, Step::Linger], false),
                    &stand,
                    &mut record_of(earlier),
                );
                let left_off = (earlier.contains(&"boot") && word == "missing")
                    || (earlier.contains(&"linger") && !on);
                let start = outcome(&results, Step::Startup);
                let boot = outcome(&results, Step::Boot);
                assert_eq!(
                    matches!(boot, Outcome::LeftOff(_)),
                    left_off,
                    "{name}: {boot:?}"
                );
                let by_hand = !left_off && word == "changed";
                assert_eq!(
                    matches!(boot, Outcome::Pending(_)),
                    by_hand,
                    "{name}: {boot:?}"
                );
                let cured = !left_off && !by_hand;
                assert_eq!(matches!(boot, Outcome::Done), cured, "{name}: {boot:?}");
                assert_eq!(
                    stand.actions().contains(&Call::StartupBoot),
                    cured,
                    "{name}: {:?}",
                    stand.actions()
                );
                // A step reports the definition where a line of its own says so: the case reads
                // the lines, and the install is the report of a file that it cures.
                let said = stand.said();
                let start_says = said.iter().any(|line| {
                    line.starts_with(&format!("{}: ", Step::Startup.title()))
                        && line.ends_with(
                            "the service definition needs a fix. Run `kr host startup` to see why",
                        )
                });
                let boot_says = said.iter().any(|line| {
                    line.starts_with(&format!("{}: ", Step::Boot.title()))
                        && line.contains("service definition")
                });
                assert_eq!(boot_says, by_hand, "{name}: {said:?}");
                assert_eq!(
                    usize::from(start_says) + usize::from(boot_says) + usize::from(cured),
                    1,
                    "{name}: {said:?}"
                );
                assert_eq!(start_says, matches!(start, Outcome::Pending(_)), "{name}");
                assert!(!definition_unreported(&results), "{name}");
                assert_eq!(
                    next_commands(&results).is_empty(),
                    cured,
                    "{name}: {results:?}"
                );
            }
        }
    }
}

/// The words that a left-off boot step says of a file that only the person's hand cures, where the
/// keys are in the owner-only directory and no boot start is chosen: what is wrong with the file
/// and what to do with it, and no command that sets the boot start.
fn left_off_sentence(word: &str) -> String {
    let show = "`kr host startup`";
    match word {
        "changed" => format!(
            "the service definition was changed after kr wrote it; restore it or remove it; {show} says more"
        ),
        "foreign" => format!(
            "a file that kr did not write stands where the service definition belongs; remove it; {show} says more"
        ),
        "unrecorded" => format!(
            "the service definition is what kr writes, and kr has no record of writing it; remove it; {show} says more"
        ),
        other => panic!("no left-off words for {other}"),
    }
}

#[test]
fn a_left_off_boot_start_beside_a_file_that_needs_the_persons_hand_says_the_files_words_and_lists_the_startup_command_once()
 {
    let world = World::new();
    let directory = Some(("directory", Manager::Answers));
    let on = written_startup("service", directory, "matches", true);
    let outdated = written_startup("service", directory, "outdated", true);
    for word in ["changed", "foreign", "unrecorded"] {
        // The file is wrong and the unit is gone at the boot step's read.
        let wrong = written_startup("service", directory, word, false);
        for (scene, start, marked) in [
            ("no mark from the start choice", on, false),
            ("a mark from the start choice", outdated, true),
        ] {
            let name = format!("{word}: {scene}");
            let stand = Stand::new().answering_in_turn(
                "kr host startup --set standalone",
                &[Some(start), Some(wrong)],
            );
            let results = execute(
                &linux(&world, false, false),
                &only(&[Step::Startup, Step::Boot, Step::Linger], false),
                &stand,
                &mut record_of(&["boot"]),
            );
            let found = outcome(&results, Step::Startup);
            assert_eq!(
                matches!(found, Outcome::LeftToBoot),
                marked,
                "{name}: {found:?}"
            );
            assert_eq!(definition_unreported(&results), marked, "{name}");
            let boot = outcome(&results, Step::Boot);
            assert!(matches!(boot, Outcome::LeftOff(_)), "{name}: {boot:?}");
            let line = format!(
                "{}: left off: {}",
                Step::Boot.title(),
                left_off_sentence(word)
            );
            let said = stand.said();
            assert_eq!(
                said.iter().filter(|one| **one == line).count(),
                1,
                "{name}: {said:?}"
            );
            // A person who left the boot start off is not told to turn it on: no line and no
            // step's words name the command that sets it.
            assert!(
                said.iter().all(|one| !one.contains("--boot")),
                "{name}: {said:?}"
            );
            for (step, found) in &results {
                let words = found.detail().map(ToString::to_string).unwrap_or_default();
                assert!(!words.contains("--boot"), "{name}: {step:?}: {words}");
            }
            // Lingering copies the boot step's words and says nothing of its own.
            let linger = format!("{}: ", Step::Linger.title());
            assert!(
                said.iter().all(|one| !one.starts_with(&linger)),
                "{name}: {said:?}"
            );
            assert!(
                !stand.actions().contains(&Call::StartupBoot),
                "{name}: {:?}",
                stand.actions()
            );
            assert!(stand.past_the_answers().is_empty(), "{name}");
            // Not ready, and the one command of the closing is the plain one.
            assert_eq!(next_commands(&results), ["kr host startup"], "{name}");
        }
    }
}

#[test]
fn a_left_off_boot_start_that_is_still_chosen_names_the_boot_starts_service_definition() {
    let world = World::new();
    let directory = Some(("directory", Manager::Answers));
    let on = written_startup("service", directory, "matches", true);
    // The choice stands in the writer's record and the file was changed, but the manager no longer
    // enables the unit.
    let off = with_the_member(
        written_startup("service", directory, "changed", true),
        r#""boot_enabled":true"#,
        r#""boot_enabled":false"#,
    );
    let stand =
        Stand::new().answering_in_turn("kr host startup --set standalone", &[Some(on), Some(off)]);
    let results = execute(
        &linux(&world, false, false),
        &only(&[Step::Startup, Step::Boot, Step::Linger], false),
        &stand,
        &mut record_of(&["boot"]),
    );
    let boot = outcome(&results, Step::Boot);
    assert!(matches!(boot, Outcome::LeftOff(_)), "{boot:?}");
    let line = format!(
        "{}: left off: the boot start's service definition was changed after kr wrote it; restore it or remove it; `kr host startup` says more",
        Step::Boot.title()
    );
    let said = stand.said();
    assert_eq!(
        said.iter().filter(|one| **one == line).count(),
        1,
        "{said:?}"
    );
    assert!(
        said.iter().all(|one| !one.contains("--boot")),
        "no line turns the boot start on: {said:?}"
    );
    assert!(!stand.actions().contains(&Call::StartupBoot));
    assert!(stand.past_the_answers().is_empty());
    assert_eq!(next_commands(&results), ["kr host startup"]);
}

#[test]
fn a_chosen_boot_start_that_is_on_beside_a_changed_file_names_the_boot_starts_service_definition_and_the_repair()
 {
    let world = World::new();
    // The choice stands and the unit is on, so the boot start is not left off: the file needs the
    // person's hand, and the words name the repair before the install.
    let changed = written_startup(
        "service",
        Some(("directory", Manager::Answers)),
        "changed",
        true,
    );
    let stand = Stand::new().replying("kr host startup --set standalone", changed);
    let results = execute(
        &linux(&world, false, false),
        &only(&[Step::Startup, Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    let boot = outcome(&results, Step::Boot);
    assert!(matches!(boot, Outcome::Pending(_)), "{boot:?}");
    let line = format!(
        "{}: not done yet: the boot start's service definition was changed after kr wrote it; restore it or remove it, then run `kr host startup --set service --boot`; `kr host startup` says more",
        Step::Boot.title()
    );
    let said = stand.said();
    assert_eq!(
        said.iter().filter(|one| **one == line).count(),
        1,
        "{said:?}"
    );
    assert!(!stand.actions().contains(&Call::StartupBoot));
    assert_eq!(
        next_commands(&results),
        ["kr host startup --set service --boot", "kr host startup"]
    );
}

#[test]
fn a_boot_start_installed_in_this_run_is_said_beside_lingerings_own_left_off_line() {
    let world = World::new();
    let on = r#"{"ok":true,"linger":"on","recorded":true}"#;
    let off = r#"{"ok":true,"linger":"off","recorded":true}"#;
    let outdated = written_startup(
        "service",
        Some(("directory", Manager::Answers)),
        "outdated",
        true,
    );
    let stand = Stand::new()
        .replying("kr host startup --set standalone", outdated)
        .answering_in_turn("kr host linger --enable", &[Some(on), Some(off)]);
    let results = execute(
        &linux(&world, false, false),
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut record_of(&["boot", "linger"]),
    );
    let boot = outcome(&results, Step::Boot);
    assert!(matches!(boot, Outcome::Done), "{boot:?}");
    let linger = outcome(&results, Step::Linger);
    assert!(matches!(linger, Outcome::LeftOff(_)), "{linger:?}");
    assert!(stand.past_the_answers().is_empty());
    assert!(stand.actions().contains(&Call::StartupBoot));
    assert!(!stand.actions().contains(&Call::LingerEnable));
    let said = stand.said();
    let installed = said
        .iter()
        .position(|line| line == "The boot start is installed.");
    assert!(installed.is_some(), "the install is said: {said:?}");
    let left_off = said
        .iter()
        .position(|line| line.starts_with(&format!("{}: left off", Step::Linger.title())));
    assert!(left_off.is_some(), "lingering's own line is said: {said:?}");
    assert!(installed < left_off, "{said:?}");
    assert_eq!(
        said.iter()
            .filter(|line| *line == "The boot start is installed.")
            .count(),
        1,
        "{said:?}"
    );
}

#[test]
fn a_mark_stays_beside_a_failed_host_start_a_failed_read_moved_keys_and_a_boot_section_that_is_gone()
 {
    let world = World::new();
    let directory = Some(("directory", Manager::Answers));
    let outdated = written_startup("service", directory, "outdated", true);
    let moved = with_the_member(
        written_startup(
            "service",
            Some(("keyring", Manager::NotAsked)),
            "outdated",
            true,
        ),
        r#""boot_keys_moved":false"#,
        r#""boot_keys_moved":true"#,
    );
    let missing = written_startup_missing_with_no_record(directory);
    let scenes = [
        (
            "a host start that failed",
            vec![Step::Startup, Step::Start, Step::Boot, Step::Linger],
            true,
            vec![Some(outdated)],
            vec![],
        ),
        (
            "a failed read of the startup document at the boot step",
            vec![Step::Startup, Step::Boot, Step::Linger],
            false,
            vec![Some(outdated), None],
            vec![],
        ),
        (
            "keys that moved between the two reads",
            vec![Step::Startup, Step::Boot, Step::Linger],
            false,
            vec![Some(outdated), Some(moved)],
            vec![],
        ),
        (
            "no boot section beside an earlier record",
            vec![Step::Startup, Step::Boot, Step::Linger],
            false,
            vec![Some(outdated), Some(missing)],
            vec!["boot"],
        ),
    ];
    for (name, steps, restart_fails, answers, earlier) in scenes {
        let mut stand =
            Stand::new().answering_in_turn("kr host startup --set standalone", &answers);
        if restart_fails {
            stand = stand.failing("kr host restart");
        }
        let results = execute(
            &linux(&world, false, false),
            &only(&steps, false),
            &stand,
            &mut record_of(&earlier),
        );
        let found = outcome(&results, Step::Startup);
        assert!(matches!(found, Outcome::LeftToBoot), "{name}: {found:?}");
        assert!(definition_unreported(&results), "{name}: {results:?}");
        assert!(stand.past_the_answers().is_empty(), "{name}");
        assert!(
            !stand.actions().contains(&Call::StartupBoot),
            "{name}: {:?}",
            stand.actions()
        );
        // Not ready, with the one command once.
        let list = next_commands(&results);
        assert!(!list.is_empty(), "{name}");
        assert_eq!(
            list.iter().filter(|one| *one == "kr host startup").count(),
            1,
            "{name}: {list:?}"
        );
    }
}

/// How a run of the service-start table goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartRun {
    /// A run at a terminal on Linux: the boot pair is in its course.
    Terminal,
    /// A run that answers yes, on Linux: it declines the boot pair.
    Yes,
    /// A Mac: it has no boot pair, and its document has no boot choice.
    Mac,
}

/// One row of the service-start table: a chosen service start whose definition's file is in a word
/// of the writer that is not `matches`, in a run, with the host's keys, the manager's answer and a
/// record that says whether setup set the boot start up before.
#[derive(Clone, Copy, Debug)]
struct StartRow {
    word: &'static str,
    run: StartRun,
    keys: &'static str,
    manager: Manager,
    left_off: bool,
}

/// The words that only the person's hand cures: setup makes no install for them.
const BY_HAND: [&str; 3] = ["changed", "foreign", "unrecorded"];

impl StartRow {
    fn name(&self) -> String {
        format!(
            "{} / {:?} / keys {} / manager {:?} / {}",
            self.word,
            self.run,
            self.keys,
            self.manager,
            if self.left_off {
                "left off"
            } else {
                "no record"
            }
        )
    }

    fn by_hand(&self) -> bool {
        BY_HAND.contains(&self.word)
    }

    /// Whether the boot step reads the definition and goes on to act on it: a terminal run, the
    /// keys in the owner-only directory and a manager that answers (the keyring host has no manager
    /// to ask, and the writer says null there).
    fn boot_reads_it(&self) -> bool {
        self.run == StartRun::Terminal
            && ((self.keys == "directory" && self.manager == Manager::Answers)
                || self.keys == "keyring")
    }

    /// Whether the boot step cures the word: the writer's remedy for a missing, outdated or earlier
    /// file is the boot install, and the writer refuses it unless the keys are in the directory.
    fn installs(&self) -> bool {
        self.boot_reads_it() && self.keys == "directory" && !self.by_hand() && !self.left_off
    }

    /// Whether the boot step says what the person does by hand: not where the record says that
    /// setup set the boot start up before, since a boot start that is off is left off, and the
    /// start choice then reports the word.
    fn says_by_hand(&self) -> bool {
        self.boot_reads_it() && self.by_hand() && !self.left_off
    }

    /// Whether the run ends as ready: only where the install cured the word.
    fn ready(&self) -> bool {
        self.installs()
    }

    /// The closing's list, in the steps' order, each command once: the start choice's own command
    /// where it reports the definition, then the commands of the boot step's own end.
    fn list(&self) -> Vec<&'static str> {
        let mut raw: Vec<&'static str> = Vec::new();
        if !(self.installs() || self.says_by_hand()) {
            raw.push("kr host startup");
        }
        if self.run == StartRun::Terminal {
            match (self.keys, self.manager) {
                ("directory", Manager::Answers) if self.says_by_hand() => {
                    raw.extend(["kr host startup --set service --boot", "kr host startup"]);
                }
                ("keyring", _) if self.says_by_hand() => raw.push("kr host startup"),
                ("not_chosen", _) => raw.extend(["kr host restart", "kr setup"]),
                ("unreadable", _) | ("directory", Manager::Unread) => {
                    raw.push("kr host startup");
                }
                _ => {}
            }
        }
        let mut list = Vec::new();
        for command in raw {
            if !list.contains(&command) {
                list.push(command);
            }
        }
        list
    }
}

/// The rows of the table: each word that is not `matches`, in the shape that the writer prints for
/// it, in a run that has the boot pair (every keys and manager state that the writer prints, with a
/// left-off record and without) and in the two kinds of run that have none (a Mac; the option that
/// answers yes).
///
/// Not in the table, because the writer cannot print them: a manager's answer other than null
/// beside keys that are not in the directory (the writer asks no manager there), and a Mac's boot
/// choice. A left-off record is a column of the Linux terminal runs only: the other runs do not
/// read it.
fn start_rows() -> Vec<StartRow> {
    let words = [
        "missing",
        "outdated",
        "earlier",
        "changed",
        "foreign",
        "unrecorded",
    ];
    let keys_and_manager = [
        ("directory", Manager::Answers),
        ("directory", Manager::Absent),
        ("directory", Manager::Unread),
        ("keyring", Manager::NotAsked),
        ("not_chosen", Manager::NotAsked),
        ("unreadable", Manager::NotAsked),
    ];
    let mut rows = Vec::new();
    for word in words {
        if word != "earlier" {
            rows.push(StartRow {
                word,
                run: StartRun::Mac,
                keys: "",
                manager: Manager::NotAsked,
                left_off: false,
            });
        }
        for (keys, manager) in keys_and_manager {
            for run in [StartRun::Terminal, StartRun::Yes] {
                for left_off in [false, true] {
                    let row = StartRow {
                        word,
                        run,
                        keys,
                        manager,
                        left_off,
                    };
                    // The record is read by the boot step only: a run that answers yes has none.
                    if left_off && run == StartRun::Yes {
                        continue;
                    }
                    rows.push(row);
                }
            }
        }
    }
    rows
}

/// The host, the options of the run, the stand-in and the record of one row.
fn start_run(row: StartRow, world: &World) -> (Host, Plan, Stand, Record) {
    let (host, plan, boot_start) = match row.run {
        StartRun::Terminal | StartRun::Yes => (
            linux(world, false, false),
            only(
                &[Step::Startup, Step::Boot, Step::Linger],
                row.run == StartRun::Yes,
            ),
            Some((row.keys, row.manager)),
        ),
        StartRun::Mac => {
            let mut mac = linux(world, true, false);
            mac.macos = true;
            (
                mac,
                only(
                    &[Step::Startup, Step::Login, Step::Boot, Step::Linger],
                    false,
                ),
                None,
            )
        }
    };
    let stand = Stand::new().replying(
        "kr host startup --set standalone",
        written_startup("service", boot_start, row.word, false),
    );
    let record = if row.left_off {
        record_of(&["boot", "linger"])
    } else {
        Record::default()
    };
    (host, plan, stand, record)
}

/// The name that the harness runs the observer of the service-start table under.
const START_OBSERVER_TEST: &str = "the_closing_words_of_each_row_of_the_service_start_table";

/// Runs each row of the table with the real steps and says its closing words, as
/// `the_closing_words_of_each_end_of_the_account_step` does for the account step's runs.
#[test]
#[ignore = "the observer of the closing words, started by the case that reads them"]
fn the_closing_words_of_each_row_of_the_service_start_table() {
    if std::env::var_os(CLOSING_OBSERVER).is_none() {
        return;
    }
    println!();
    for row in start_rows() {
        let world = World::new();
        let (host, plan, stand, record) = start_run(row, &world);
        // A run reads its record from the state folder.
        if row.left_off {
            record.write(&world.state()).expect("a setup record");
        }
        println!("== {}", row.name());
        let _completion = run_steps(&host, &plan, &stand, false);
    }
    println!("== end");
}

#[test]
fn a_service_start_whose_definition_is_not_right_is_reported_by_exactly_one_step_and_never_ends_as_ready_over_it()
 {
    let rows = start_rows();
    let printed = closing_words_of_each_run(START_OBSERVER_TEST);
    for row in rows {
        let name = row.name();
        let world = World::new();
        let (host, plan, stand, mut record) = start_run(row, &world);
        let results = execute(&host, &plan, &stand, &mut record);
        // The start choice reports the definition where it gives its own line; the boot step
        // reports it where it cures it or says what to do by hand. The case reads the said lines:
        // exactly one of them reports it, and a boot step that is left off beside a file that only
        // the person's hand cures says the file's words too, beside the start choice's line.
        let start = outcome(&results, Step::Startup);
        let said = stand.said();
        let start_says = said.iter().any(|line| {
            line.starts_with(&format!("{}: ", Step::Startup.title()))
                && line.ends_with(
                    "the service definition needs a fix. Run `kr host startup` to see why",
                )
        });
        let boot_says = said.iter().any(|line| {
            line.starts_with(&format!("{}: ", Step::Boot.title()))
                && line.contains("service definition")
        });
        let says_left_off =
            row.boot_reads_it() && row.keys == "directory" && row.by_hand() && row.left_off;
        // The install runs only where the writer accepts it: keys in the directory, and a file
        // that the install cures.
        let installed = stand.calls().contains(&Call::StartupBoot);
        assert_eq!(installed, row.installs(), "{name}: {:?}", stand.calls());
        assert_eq!(
            usize::from(start_says)
                + usize::from(boot_says && !says_left_off)
                + usize::from(installed),
            1,
            "{name}: exactly one step reports the definition: {said:?}"
        );
        assert_eq!(
            boot_says,
            row.says_by_hand() || says_left_off,
            "{name}: {said:?}"
        );
        assert_eq!(start_says, matches!(start, Outcome::Pending(_)), "{name}");
        if !start_says {
            assert!(matches!(start, Outcome::LeftToBoot), "{name}: {start:?}");
        }
        assert!(
            !installed || (row.keys == "directory" && !BY_HAND.contains(&row.word)),
            "{name}: the writer refuses this install"
        );
        assert!(
            !stand.actions().contains(&Call::StartupStandalone),
            "{name}: {:?}",
            stand.actions()
        );
        // Where the writer refuses the boot install (the keys are not in the directory, or the file
        // is one that only the person's hand cures), a said line names the boot command only
        // inside the by-hand words of the file's state, which name the repair before it. A boot
        // start that is left off has no such words: no line of it names the command. The case
        // reads every said line and every step's words.
        let refused = row.keys != "directory" || row.by_hand();
        if refused {
            let by_hand_words = row.keys == "directory" && row.by_hand() && !row.left_off;
            let names_it_after_the_repair = |line: &str| {
                by_hand_words
                    && line
                        .find("remove it, then run")
                        .zip(line.find("--boot"))
                        .is_some_and(|(repair, boot)| repair < boot)
            };
            for (step, found) in &results {
                let words = found.detail().map(ToString::to_string).unwrap_or_default();
                assert!(
                    !words.contains("--boot") || names_it_after_the_repair(&words),
                    "{name}: {step:?}: {words}"
                );
            }
            for line in &said {
                assert!(
                    !line.contains("--boot") || names_it_after_the_repair(line),
                    "{name}: {line}"
                );
            }
        }
        if row.keys != "directory" {
            assert!(
                next_commands(&results)
                    .iter()
                    .all(|command| !command.contains("--boot")),
                "{name}: {:?}",
                next_commands(&results)
            );
        }
        // The closing's list is exact, and the printed closing is that list or the ready line.
        let list = row.list();
        assert_eq!(next_commands(&results), list, "{name}");
        let words = printed
            .get(&name)
            .unwrap_or_else(|| panic!("the observer ran {name}: {printed:?}"));
        // The short ready line, which a path by hand has, is a ready line too.
        let says_ready = words
            .iter()
            .any(|line| line.starts_with("KalaReach is ready."));
        assert_eq!(says_ready, row.ready(), "{name}: {words:?}");
        match words.iter().position(|line| line == "Not done yet. Run:") {
            Some(at) => assert_eq!(&words[at + 1..], list.as_slice(), "{name}: {words:?}"),
            None => assert!(list.is_empty(), "{name}: {words:?}"),
        }
    }
}

#[test]
fn the_start_choice_reads_the_definition_only_for_a_service_start() {
    let world = World::new();
    let document = |controller: &str| -> &'static str {
        Box::leak(
            format!(
                r#"{{"ok":true,"environment_id":"x","startup":{{"controller":{controller},"source":"host_configuration","document":"/x","document_state":"loaded","revision":"1","definition_unestablished":"the service record cannot be read"}}}}"#
            )
            .into_boxed_str(),
        )
    };
    let run = |controller: &str| {
        let stand = Stand::new().replying("kr host startup --set standalone", document(controller));
        let results = execute(
            &world.with_everything(),
            &only(&[Step::Startup], false),
            &stand,
            &mut Record::default(),
        );
        (outcome(&results, Step::Startup).clone(), stand)
    };
    // A service start beside a record that cannot be read: the step could not read.
    let (service, _) = run(r#""service""#);
    assert!(matches!(service, Outcome::CouldNotRead(_)), "{service:?}");
    // A standalone start stands, and nothing chosen is the step's work: the service record is no
    // part of either.
    let (standalone, _) = run(r#""standalone""#);
    assert!(matches!(standalone, Outcome::AlreadyDone), "{standalone:?}");
    let (none, stand) = run("null");
    assert!(matches!(none, Outcome::Done), "{none:?}");
    assert!(stand.actions().contains(&Call::StartupStandalone));
}

#[test]
fn a_start_that_the_person_chose_while_the_prompt_waited_is_not_replaced() {
    let world = World::new();
    let host = world.with_everything();
    // No identity stands when the opening is printed. In another terminal the person then chooses
    // a service start, which records an identity, and the Enter follows: the step acts on what
    // stands at its own time.
    let stand = Stand::new()
        .with_identity(Environment::Absent)
        .with_identity_changing_at_the_enter(Environment::Recorded)
        .replying("kr host startup --set standalone", SERVICE_CHOSEN);
    let run = run_course(&host, &only(&[Step::Startup], false), &stand, false);
    assert_eq!(stand.asks(), 1, "the opening asked once");
    assert!(
        !stand.actions().contains(&Call::StartupStandalone),
        "a service start that was chosen meanwhile is replaced: {:?}",
        stand.actions()
    );
    assert!(
        stand.reads().contains(&Call::StartupShow),
        "the step reads the choice at its own time: {:?}",
        stand.reads()
    );
    assert!(stand.identity_reads() >= 1, "the step reads the identity");
    assert!(!run.took_a_step, "the step found its work done");
}

/// `kr host startup --json` of a host whose boot start is recorded and enabled, with the keys in
/// the owner-only directory, and the definition's file in the writer's word `state`. The writer
/// prints the words `earlier`, `unrecorded` and `foreign` only where the record has no boot
/// section, so no boot member stands beside them, and `unrecorded` and `foreign` only where a
/// service start is chosen.
fn startup_with_the_definition_in(state: &str) -> &'static str {
    let boot = !matches!(state, "earlier" | "unrecorded" | "foreign");
    let controller = if matches!(state, "unrecorded" | "foreign") {
        "service"
    } else {
        "standalone"
    };
    written_startup(
        controller,
        Some(("directory", Manager::Answers)),
        state,
        boot,
    )
}

#[test]
fn a_failed_read_of_lingering_after_the_boot_start_was_made_says_nothing_further_was_changed() {
    let world = World::new();
    let host = linux(&world, false, false);
    // The pair reads lingering before either half changes (the system answers); the boot start is
    // made; lingering's own read, at its own time, then fails.
    let stand = Stand::new()
        .holding("keys-directory")
        .with_lingering_unread_after_its_first_read();
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert!(
        matches!(outcome(&results, Step::Boot), Outcome::Done),
        "{:?}",
        outcome(&results, Step::Boot)
    );
    let Outcome::CouldNotRead(words) = outcome(&results, Step::Linger) else {
        panic!("{:?}", outcome(&results, Step::Linger));
    };
    let words = words.said();
    assert!(words.contains("nothing further was changed"), "{words}");
    assert!(!words.contains("nothing was changed"), "{words}");
    assert!(!stand.calls().contains(&Call::LingerEnable));
    // ONE line says that this run installed the boot start, before lingering's own line.
    let said = stand.said();
    let installed = said
        .iter()
        .position(|line| line == "The boot start is installed.");
    assert!(installed.is_some(), "the boot start's line: {said:?}");
    let own = said
        .iter()
        .position(|line| line.starts_with(Step::Linger.title()));
    assert!(own.is_some(), "lingering's own line: {said:?}");
    assert!(installed < own, "{said:?}");
    assert_eq!(
        said.iter()
            .filter(|line| *line == "The boot start is installed.")
            .count(),
        1,
        "{said:?}"
    );
}

#[test]
fn a_battery_probe_that_failed_counts_as_a_battery_and_a_probe_without_one_does_not() {
    // No text: the probe could not start, did not end in time or ended with a failure.
    assert!(battery_from(None));
    assert!(battery_from(Some(
        "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1234)\t87%; discharging"
    )));
    assert!(!battery_from(Some("Now drawing from 'AC Power'\n")));
    assert!(!battery_from(Some("")));
}

#[test]
fn a_pair_that_is_off_in_both_halves_names_each_half_s_command_in_order() {
    let world = World::new();
    let host = linux(&world, false, false);
    // An earlier setup made the boot start and lingering; the person turned both off.
    let stand = Stand::new().holding("keys-directory");
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut record_of(&["boot", "linger"]),
    );
    let Outcome::LeftOff(words) = outcome(&results, Step::Boot) else {
        panic!("{:?}", outcome(&results, Step::Boot));
    };
    let words = words.said();
    let boot = words.find("kr host startup --set service --boot");
    assert!(boot.is_some(), "{words}");
    let linger = words.find("kr host linger --enable");
    assert!(linger.is_some(), "{words}");
    assert!(boot < linger, "the boot command first: {words}");
    assert!(!stand.calls().contains(&Call::StartupBoot));
    // A step that was left off is no unfinished step: the closing's list holds none of its commands.
    assert!(
        next_commands(&results).is_empty(),
        "{:?}",
        next_commands(&results)
    );
}

#[test]
fn the_boot_start_reader_does_what_the_writers_remedy_says_for_each_of_its_seven_words() {
    let world = World::new();
    let host = linux(&world, false, false);
    let run = |state: &str, earlier: &[&str]| {
        let stand = Stand::new().holding("keys-directory").replying(
            "kr host startup --set standalone",
            startup_with_the_definition_in(state),
        );
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut record_of(earlier),
        );
        (results, stand)
    };
    // `matches`: the boot start stands.
    let (results, stand) = run("matches", &[]);
    assert!(matches!(
        outcome(&results, Step::Boot),
        Outcome::AlreadyDone
    ));
    assert!(!stand.calls().contains(&Call::StartupBoot));
    // The remedy is the install alone: setup runs it, whether or not an earlier setup made the
    // boot start, except for a file that is missing where an earlier setup made it.
    for state in ["missing", "outdated", "earlier"] {
        let (results, stand) = run(state, &[]);
        assert!(
            matches!(outcome(&results, Step::Boot), Outcome::Done),
            "{state}: {:?}",
            outcome(&results, Step::Boot)
        );
        assert!(stand.calls().contains(&Call::StartupBoot), "{state}");
    }
    let (results, stand) = run("outdated", &["boot"]);
    assert!(
        matches!(outcome(&results, Step::Boot), Outcome::Done),
        "outdated after an earlier setup: {:?}",
        outcome(&results, Step::Boot)
    );
    assert!(stand.calls().contains(&Call::StartupBoot));
    // A boot start that is off, where the record says that setup set it up before, is left off
    // whatever the definition's word is: a person's choice is not undone.
    for state in ["missing", "earlier"] {
        let (results, stand) = run(state, &["boot"]);
        assert!(
            matches!(outcome(&results, Step::Boot), Outcome::LeftOff(_)),
            "{state}: {:?}",
            outcome(&results, Step::Boot)
        );
        assert!(!stand.calls().contains(&Call::StartupBoot), "{state}");
    }
    // The remedy needs the person's hand first: not done yet, with `kr host startup`, and no
    // install that cannot cure it (the install reads a file with no record as foreign and refuses).
    for state in ["changed", "foreign", "unrecorded"] {
        for earlier in [&[][..], &["boot"][..]] {
            let (results, stand) = run(state, earlier);
            assert!(!stand.calls().contains(&Call::StartupBoot), "{state}");
            // A boot start that the person turned off is left off whatever the word is: the
            // writer prints `foreign` and `unrecorded` only where the record has no boot section,
            // so an earlier setup's boot start is off beside them. A `changed` file beside a boot
            // start that is still on is the person's to put right.
            if !earlier.is_empty() && state != "changed" {
                assert!(
                    matches!(outcome(&results, Step::Boot), Outcome::LeftOff(_)),
                    "{state}: {:?}",
                    outcome(&results, Step::Boot)
                );
                continue;
            }
            let Outcome::Pending(words) = outcome(&results, Step::Boot) else {
                panic!("{state}: {:?}", outcome(&results, Step::Boot));
            };
            assert!(words.said().contains("`kr host startup`"), "{words:?}");
        }
    }
    // A word that setup does not know is a read that could not be made.
    let (results, stand) = run("unheard-of", &[]);
    assert_eq!(outcome(&results, Step::Boot).word(), "could not read");
    assert!(!stand.calls().contains(&Call::StartupBoot));
}

#[test]
fn a_manager_that_was_asked_and_gave_no_answer_is_unread_and_the_key_record_that_is_unread_is_never_moved()
 {
    let world = World::new();
    let host = linux(&world, false, false);
    let startup = |boot_start: &'static str, definition: &'static str| -> &'static str {
        Box::leak(
            format!(
                r#"{{"ok":true,"environment_id":"x","startup":{{"controller":"standalone","source":"host_configuration","document":"/x","document_state":"loaded","revision":"1","boot_start":{boot_start},"definition":{definition}}}}}"#
            )
            .into_boxed_str(),
        )
    };
    let run = |document: &'static str, earlier: &[&str]| {
        let stand = Stand::new()
            .holding("keys-directory")
            .replying("kr host startup --set standalone", document);
        let results = execute(
            &host,
            &only(&[Step::Boot, Step::Linger], false),
            &stand,
            &mut record_of(earlier),
        );
        (results, stand)
    };
    // The tool did not answer: `manager` is null with `manager_unread` beside it. It reads as
    // 'could not read', says nothing was changed and makes no boot start.
    let (results, stand) = run(
        startup(
            r#"{"keys":"directory","manager":null,"manager_unread":"systemctl did not answer within 10 seconds"}"#,
            "null",
        ),
        &[],
    );
    assert_eq!(outcome(&results, Step::Boot).word(), "could not read");
    assert!(
        !stand.calls().contains(&Call::StartupBoot) && !stand.calls().contains(&Call::LingerEnable),
        "{:?}",
        typed(&stand.calls())
    );
    // A key record that could not be read ends 'could not read' before any other branch, a moved
    // flag that the document carries included.
    let (results, stand) = run(
        startup(
            r#"{"keys":"unreadable"}"#,
            r#"{"state":"matches","boot":true,"boot_enabled":true,"boot_keys_moved":true}"#,
        ),
        &["boot", "linger"],
    );
    assert_eq!(outcome(&results, Step::Boot).word(), "could not read");
    assert!(!stand.calls().contains(&Call::StartupBoot));
    // Moved keys end 'not done yet' in every order of the branches: standing, not enabled, a file
    // that is missing, and a pair that an earlier setup made.
    for (definition, earlier) in [
        (
            r#"{"state":"matches","boot":true,"boot_enabled":true,"boot_keys_moved":true}"#,
            &[][..],
        ),
        (
            r#"{"state":"matches","boot":true,"boot_enabled":false,"boot_keys_moved":true}"#,
            &["boot"][..],
        ),
        (
            r#"{"state":"missing","boot":true,"boot_enabled":true,"boot_keys_moved":true}"#,
            &["boot", "linger"][..],
        ),
    ] {
        let (results, stand) = run(startup(r#"{"keys":"keyring"}"#, definition), earlier);
        assert_eq!(
            outcome(&results, Step::Boot).word(),
            "not done yet",
            "{definition}: {:?}",
            outcome(&results, Step::Boot)
        );
        assert!(!stand.calls().contains(&Call::StartupBoot), "{definition}");
    }
}

#[test]
fn a_path_of_two_files_where_the_second_cannot_be_written_keeps_the_first_in_the_record() {
    if kr_ipc::paths::current_uid() == 0 {
        kr_ipc::testing::stand_down("the superuser can write a file that has no write right");
        return;
    }
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    // The second file can be read and not written: each file has its own result.
    let locked = world.home().join(".bash_profile");
    fs::write(&locked, "").expect("a file");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).expect("a mode");
    let mut record = Record::default();
    let stand = Stand::new();
    let results = execute(&host, &only(&[Step::Path], false), &stand, &mut record);
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Failed(_)),
        "{:?}",
        outcome(&results, Step::Path)
    );
    let bashrc = world.home().join(".bashrc");
    let text = fs::read_to_string(&bashrc).expect("the first file was written");
    assert_eq!(count(&text, path::BEGIN), 1, "{text}");
    assert!(
        record.path_files.contains(&bashrc),
        "the record names the file that was written: {:?}",
        record.path_files
    );
    assert!(
        !record.path_files.contains(&locked),
        "the record names no file that was not written: {:?}",
        record.path_files
    );
    let said = stand.said();
    assert!(
        said.iter()
            .any(|line| line.starts_with("kr is on your search path in ")),
        "the line says what was written: {said:?}"
    );
}

#[test]
fn two_written_files_say_to_open_a_new_terminal_once_after_the_file_lines() {
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    let stand = Stand::new();
    let results = execute(
        &host,
        &only(&[Step::Path], false),
        &stand,
        &mut Record::default(),
    );
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Done),
        "{:?}",
        outcome(&results, Step::Path)
    );
    let said = stand.said();
    let files = said
        .iter()
        .filter(|line| line.starts_with("kr is on your search path in "))
        .count();
    assert_eq!(files, 2, "{said:?}");
    let once = said
        .iter()
        .filter(|line| *line == "Open a new terminal to use it.")
        .count();
    assert_eq!(once, 1, "{said:?}");
    assert_eq!(
        said.last().map(String::as_str),
        Some("Open a new terminal to use it."),
        "{said:?}"
    );
}

#[test]
fn a_profile_left_off_prevents_a_promise_about_the_next_terminal() {
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    let Choice::Files(files) = path::choose(&host.layout, host.shell.as_deref(), host.macos) else {
        panic!("a shell with files");
    };
    assert_eq!(files.len(), 2, "bash has two files");
    // An earlier run set the first file up and the person took the block out; the second is new.
    let mut record = Record {
        version: Record::VERSION,
        steps: BTreeMap::from([("path".to_owned(), "done".to_owned())]),
        path_files: vec![files[0].file.clone()],
    };
    let stand = Stand::new();
    let results = execute(&host, &only(&[Step::Path], false), &stand, &mut record);
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::LeftOff(_)),
        "{:?}",
        outcome(&results, Step::Path)
    );
    let said = stand.said();
    let written = said
        .iter()
        .position(|line| line.starts_with("kr is on your search path in "))
        .unwrap_or_else(|| panic!("the written file's line: {said:?}"));
    let left = said
        .iter()
        .position(|line| line.contains(": left off: "))
        .unwrap_or_else(|| panic!("the left-off file's line: {said:?}"));
    assert!(written < left, "{said:?}");
    assert!(
        said[left].contains(&files[0].file.display().to_string()),
        "{said:?}"
    );
    assert!(
        said[written].contains(&files[1].file.display().to_string()),
        "{said:?}"
    );
    assert!(
        said.iter()
            .all(|line| !line.contains("Open a new terminal")),
        "{said:?}"
    );
    assert!(acted(&results));
    assert!(
        record.path_files.contains(&files[0].file) && record.path_files.contains(&files[1].file)
    );
    let first = fs::read(&files[1].file).expect("the new profile");
    let again = execute(
        &host,
        &only(&[Step::Path], true),
        &Stand::new(),
        &mut record,
    );
    assert!(matches!(outcome(&again, Step::Path), Outcome::LeftOff(_)));
    assert!(!acted(&again));
    assert_eq!(fs::read(&files[1].file).expect("the profile"), first);
    assert!(!files[0].file.exists());
}

#[test]
fn the_saved_record_names_the_file_of_a_path_step_that_failed_at_its_second_file() {
    if kr_ipc::paths::current_uid() == 0 {
        kr_ipc::testing::stand_down("the superuser can write a file that has no write right");
        return;
    }
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    let locked = world.home().join(".bash_profile");
    fs::write(&locked, "").expect("a file");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).expect("a mode");
    let stand = Stand::new();
    let _completion = run_steps(&host, &only(&[Step::Path], false), &stand, false);
    // The step wrote one file and failed at the next: it counts as an act, and the record is saved.
    let Loaded::Found(saved) = Record::read(&world.state()) else {
        panic!("the record was saved");
    };
    let bashrc = world.home().join(".bashrc");
    assert!(
        saved.path_files.contains(&bashrc) && !saved.path_files.contains(&locked),
        "{:?}",
        saved.path_files
    );
    assert!(saved.holds(Step::Path), "the written file has its marker");
}

#[test]
fn the_saved_record_holds_the_agent_that_a_partly_done_step_connected() {
    let world = World::new();
    let host = world.with_everything();
    // Claude Code's status cannot be read; Codex is connected by this run.
    let stand = Stand::new().replying("kr skill install --agent claude-code --scope user", "{}");
    let _completion = run_steps(
        &host,
        &only(&[Step::Start, Step::Agents], false),
        &stand,
        false,
    );
    let Loaded::Found(saved) = Record::read(&world.state()) else {
        panic!("the record was saved");
    };
    assert!(saved.holds(Step::Agents), "{saved:?}");
}

#[test]
fn the_record_keeps_the_files_of_other_shells_and_a_file_that_stays_off_is_said_beside_the_written()
{
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = Some("bash".to_owned());
    let bashrc = world.home().join(".bashrc");
    let zshrc = world.zshrc();
    // An earlier setup wrote the zsh file too, and the person took the block out of the bash file
    // where it was made; the run is in bash with the bash profile new.
    let mut record = record_of(&["path"]);
    record.path_files = vec![bashrc.clone(), zshrc.clone()];
    let stand = Stand::new();
    let results = execute(&host, &only(&[Step::Path], false), &stand, &mut record);
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::LeftOff(_)),
        "{:?}",
        outcome(&results, Step::Path)
    );
    assert!(
        record.path_files.contains(&zshrc),
        "the file of another shell stays in the record: {:?}",
        record.path_files
    );
    let text = fs::read_to_string(&bashrc).unwrap_or_default();
    assert_eq!(
        count(&text, path::BEGIN),
        0,
        "a file that stays off is not written: {text}"
    );
    let said = stand.said();
    assert!(
        said.iter()
            .any(|line| line.contains("it was set up before and is off now")),
        "the file that stays off is said: {said:?}"
    );
    assert!(
        said.iter()
            .any(|line| line.starts_with("kr is on your search path in ")),
        "the file that was written is said: {said:?}"
    );
}

#[test]
fn two_agents_with_one_done_and_one_unread_give_each_agent_its_line_and_count_as_an_act() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new().holding("daemon").unreadable_saying(
        "kr skill install --agent codex --scope user",
        "no answer from the skill status",
    );
    let results = execute(
        &host,
        &only(&[Step::Agents], false),
        &stand,
        &mut Record::default(),
    );
    let outcome = outcome(&results, Step::Agents);
    assert_eq!(outcome.word(), "partly done", "{outcome:?}");
    assert!(acted(&results), "the part that was done counts as an act");
    let said = stand.said();
    assert!(
        said.contains(&"Claude Code is connected.".to_owned()),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|line| line.starts_with("Codex: could not read. Run `kr skill status")),
        "{said:?}"
    );
    assert!(
        has_command(
            &next_commands(&results),
            "kr skill status --agent codex --scope user"
        ),
        "{:?}",
        next_commands(&results)
    );
}

#[test]
fn interactive_setup_leaves_a_removed_agent_off_and_connects_a_new_one() {
    let world = World::new();
    world.program("codex");
    let host = world.host();
    for new_agent in [false, true] {
        if new_agent {
            world.program("claude");
        }
        let stand = Stand::new().holding("removed-codex");
        let run = run_course(&host, &only(&[Step::Agents], false), &stand, false);
        assert!(matches!(run.completion, Completion::Done));
        assert_eq!(run.took_a_step, new_agent);
        assert_eq!(stand.asks(), 1);
        let lines = stand.said().join("\n");
        assert!(
            !lines.contains("Codex is connected") && !lines.contains("trust its hooks"),
            "{lines}"
        );
        assert!(
            lines.contains("left off")
                && lines.contains("kr skill install --agent codex --scope user"),
            "{lines}"
        );
        assert_eq!(lines.contains("Claude Code is connected"), new_agent);
        assert!(lines.contains("unchanged") && lines.contains("Hooks may still be active"));
        assert!(!lines.contains("--from-setup"));
    }
}

const RECOVERY_OBSERVER: &str = "the_closing_for_an_unfinished_agent_change";

#[test]
#[ignore = "the observer of setup's closing lines, started by the case that reads them"]
fn the_closing_for_an_unfinished_agent_change() {
    if std::env::var_os(CLOSING_OBSERVER).is_none() {
        return;
    }
    println!();
    for (change, other, yes, json) in [
        ("removal", None, false, false),
        ("reinstallation", Some("new"), false, false),
        ("unconfirmed", Some("removed-claude-code"), true, false),
        ("removal", Some("reinstallation-claude-code"), true, false),
        ("unconfirmed", Some("new"), true, true),
    ] {
        println!("== {change} {}", other.unwrap_or("alone"));
        let world = World::new();
        world.program("codex");
        let mut stand = Stand::new()
            .holding("daemon")
            .holding(&format!("{change}-codex"));
        if let Some(other) = other {
            world.program("claude");
            stand = stand.holding(other);
        }
        let end = run_steps(&world.host(), &only(&[Step::Agents], yes), &stand, json);
        assert!(matches!(end, Completion::Reported(error) if error.exit_code() != 0));
        assert_eq!(stand.asks(), usize::from(!yes));
        let lines = stand.said().join("\n");
        assert!(
            !lines.contains("Codex is connected") && !lines.contains("trust its hooks"),
            "{lines}"
        );
        assert_eq!(
            lines.contains("Claude Code is connected"),
            other == Some("new")
        );
        assert!(
            lines.contains("Hooks may still be active") && !lines.contains("--from-setup"),
            "{lines}"
        );
    }
    println!("== end");
}

#[test]
fn only_the_matching_recovery_commands_close_an_unfinished_agent_setup() {
    let runs = closing_words_of_each_run(RECOVERY_OBSERVER);
    for (name, expected) in [
        (
            "removal alone",
            vec!["kr skill remove --agent codex --scope user"],
        ),
        (
            "reinstallation new",
            vec!["kr skill install --agent codex --scope user"],
        ),
        (
            "unconfirmed removed-claude-code",
            vec!["kr skill status --agent codex --scope user"],
        ),
        (
            "removal reinstallation-claude-code",
            vec![
                "kr skill install --agent claude-code --scope user",
                "kr skill remove --agent codex --scope user",
            ],
        ),
    ] {
        let lines = &runs[name];
        assert!(
            !lines.iter().any(|line| line.contains("is ready")),
            "{lines:?}"
        );
        let commands: Vec<_> = lines
            .iter()
            .filter(|line| line.starts_with("kr "))
            .map(String::as_str)
            .collect();
        assert_eq!(commands, expected, "{name}");
    }
    let report: serde_json::Value =
        serde_json::from_str(&runs["unconfirmed new"].join("\n")).expect("setup report");
    assert_eq!(report["ok"], false);
    let row = report["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|row| row["step"] == "agents")
        .expect("agents");
    assert_eq!(row["outcome"], "partly done");
    let detail = row["detail"].as_str().expect("recovery");
    assert!(
        detail.contains("Codex")
            && detail.contains("could not confirm")
            && detail.contains("kr skill status --agent codex --scope user"),
        "{detail}"
    );
    assert_eq!(report["record"]["written"], true);
}

/// A store under this home lets the real installer add hooks once the foreign one is gone.
fn skill_writer(world: &World) -> Installer {
    let store = world.home().join("store");
    let bin = store.join("current/bin");
    fs::create_dir_all(&bin).expect("a store");
    fs::write(store.join("install.json"), "{}").expect("a store record");
    let program = bin.join("kr");
    fs::write(&program, "#!/bin/sh\n").expect("a program");
    for path in [&store, &store.join("current"), &bin, &program] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("a mode");
    }
    Installer::new(
        world.home(),
        world.state().join("agent-tools"),
        program.display().to_string(),
    )
}

const INSTALL_OBSERVER: &str = "the_results_of_setup_with_a_foreign_codex_hook";

#[test]
#[ignore = "the observer of setup's report, started by the case that reads it"]
fn the_results_of_setup_with_a_foreign_codex_hook() {
    if std::env::var_os(CLOSING_OBSERVER).is_none() {
        return;
    }
    println!();
    for (name, mixed, json) in [("alone", false, false), ("both", true, true)] {
        println!("== {name}");
        let world = World::new();
        world.program("git");
        world.program("codex");
        if mixed {
            world.program("claude");
        }
        let hooks = world.home().join(".codex/hooks.json");
        fs::create_dir_all(hooks.parent().expect("a parent")).expect("a directory");
        let foreign = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/local/bin/kr agent hook codex"}]}]}}"#;
        fs::write(&hooks, foreign).expect("a foreign hook");
        let writer = skill_writer(&world);
        let run = |json| {
            let mut stand = Stand::new();
            stand.installer = Some(writer.clone());
            let end = run_steps(&world.host(), &only(&[Step::Agents], json), &stand, json);
            (end, stand)
        };
        let (end, stand) = run(json);
        let params = skill::parse("codex", "user", None).expect("Codex");
        let status = writer.status(&params).expect("the partial install");
        assert!(status.installed && !status.drift.is_empty());
        assert_eq!(fs::read_to_string(&hooks).expect("the hook"), foreign);
        assert!(
            matches!(end, Completion::Reported(error) if error.exit_code() != 0),
            "unfinished Codex install succeeded"
        );
        let lines = stand.said().join("\n");
        assert!(
            !lines.contains("Codex is connected") && !lines.contains("trust its hooks"),
            "{lines}"
        );
        assert!(lines.contains("no hook element is written"), "{lines}");
        assert_eq!(lines.contains("Claude Code is connected"), mixed);
        if mixed {
            assert!(found(&world).holds(Step::Agents));
        } else {
            assert!(matches!(Record::read(&world.state()), Loaded::Absent));
        }

        println!("== retry {name}");
        fs::write(&hooks, "{}").expect("the owner removes the conflict");
        let (end, stand) = run(false);
        assert!(matches!(end, Completion::Done));
        assert_eq!(stand.actions(), [Call::SkillInstall(Agent::Codex)]);
        assert!(
            stand
                .said()
                .iter()
                .any(|line| line.contains("trust its hooks"))
        );
        assert!(skill::is_intact(&writer.status(&params).expect("repaired")));
        assert!(found(&world).holds(Step::Agents));

        // A stop before the final journal write leaves an unfinished installation.
        let journal = world.state().join("agent-tools/codex-user.json");
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&journal).expect("journal")).expect("JSON");
        record["state"] = serde_json::json!("installing");
        fs::write(&journal, record.to_string()).expect("a stopped install");
        assert!(!writer.status(&params).expect("stopped").installed);
        let (end, stand) = run(true);
        assert!(matches!(end, Completion::Done));
        assert_eq!(stand.actions(), [Call::SkillInstall(Agent::Codex)]);
        assert!(skill::is_intact(&writer.status(&params).expect("finished")));
    }
    println!("== end");
}

#[test]
fn a_foreign_hook_keeps_setup_unfinished_until_the_install_can_finish() {
    let runs = closing_words_of_each_run(INSTALL_OBSERVER);
    assert_eq!(
        runs["alone"].last().expect("a retry"),
        Call::SkillInstall(Agent::Codex).retry()
    );
    assert!(!runs["alone"].iter().any(|line| line.contains("is ready")));
    let report: serde_json::Value =
        serde_json::from_str(&runs["both"].join("\n")).expect("the report");
    assert_eq!(report["ok"], false);
    let agents = report["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|row| row["step"] == "agents")
        .expect("agents");
    assert_eq!(agents["outcome"], "partly done");
    let detail = agents["detail"].as_str().expect("which agent");
    assert!(
        detail.contains("Codex") && !detail.contains("Claude"),
        "{detail}"
    );
    assert_eq!(report["record"]["written"], true);
}

#[test]
fn an_agent_install_that_failed_beside_one_that_connected_fails_the_run_and_keeps_the_record() {
    let codex = "kr skill install --agent codex --scope user";
    // The step: partly done in its line, which says only its word; the run fails; the document's
    // entry says which agent failed; the agent that connected is in the record.
    let world = World::new();
    let stand = Stand::new().holding("daemon").failing(codex);
    let mut record = Record::default();
    let results = execute(
        &world.with_everything(),
        &only(&[Step::Agents], false),
        &stand,
        &mut record,
    );
    let agents = outcome(&results, Step::Agents);
    assert_eq!(agents.word(), "partly done", "{agents:?}");
    assert!(agents.fails(), "{agents:?}");
    assert!(agents.detail().is_none(), "{agents:?}");
    let entry = agents.entry().expect("an entry").to_string();
    assert!(
        entry.contains("Codex") && !entry.contains("Claude"),
        "{entry}"
    );
    assert!(record.holds(Step::Agents));
    // The run: it ends with the failure, and the record that it saved holds the agent step.
    let world = World::new();
    let stand = Stand::new().holding("daemon").failing(codex);
    let completion = run_steps(
        &world.with_everything(),
        &only(&[Step::Agents], false),
        &stand,
        false,
    );
    assert!(matches!(completion, Completion::Reported(_)));
    assert!(found(&world).holds(Step::Agents));
}

#[test]
fn a_kr_that_the_path_finds_elsewhere_does_not_count_as_this_one() {
    let world = World::new();
    world.program("kr");
    let host = world.with_everything();
    let stand = Stand::new();
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Done));
    let written = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(count(&written, path::BEGIN), 1, "{written}");
}

const AGENT_FAILURE_OBSERVER: &str = "the_closing_after_an_agent_install_error";

#[test]
#[ignore = "the observer of setup's closing lines, started by the case that reads them"]
fn the_closing_after_an_agent_install_error() {
    use kr_protocol::error::ErrorCode;

    if std::env::var_os(CLOSING_OBSERVER).is_none() {
        return;
    }
    let failure = |code| {
        let error =
            kr_cli::CliError::refused_in_its_own_words(code, Shown::said("the command stopped"));
        output::tool_result(kr_cli::report::failure(&error))
            .structured_content
            .expect("failure document")
            .to_string()
    };
    println!();
    for (name, output) in [
        ("unknown", failure(ErrorCode::OutcomeUnknown)),
        ("unsupported", failure(ErrorCode::UnsupportedCapability)),
        ("broken", r#"{"ok":false,"code":"UNSUPPORTED_CAPABILITY","code":"OUTCOME_UNKNOWN","message":"do not echo this","exit_code":1}"#.to_owned()),
        ("missing", String::new()),
    ] {
        for (mode, yes, json) in [("interactive", false, false), ("yes", true, false), ("json", true, true)] {
            println!("== {name} {mode}");
            let world = World::new();
            world.program("codex");
            let install = Call::SkillInstall(Agent::Codex);
            let stand = Stand::new().holding("daemon").failing_with(install.retry(), &output, "");
            let end = run_steps(&world.host(), &only(&[Step::Agents], yes), &stand, json);
            assert!(matches!(end, Completion::Reported(error) if error.exit_code() != 0));
            assert_eq!(stand.asks(), usize::from(!yes));
            assert_eq!(stand.actions(), [install]);
            println!("== {name} {mode} messages");
            println!("{}", stand.said().join("\n"));
        }
    }
    println!("== end");
}

fn check_agent_failure(name: &str, command: &str, phrase: &str, code: Option<&str>) {
    let runs = closing_words_of_each_run(AGENT_FAILURE_OBSERVER);
    for mode in ["interactive", "yes", "json"] {
        let key = format!("{name} {mode}");
        let lines = &runs[&key];
        let message = if mode == "json" {
            let report: serde_json::Value =
                serde_json::from_str(&lines.join("\n")).expect("report");
            assert_eq!(report["ok"], false);
            let row = report["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .find(|row| row["step"] == "agents")
                .expect("agents");
            assert_eq!(row["outcome"], "failed");
            let detail = row["detail"].as_str().expect("failure detail");
            if let Some(code) = code {
                assert!(detail.contains(code), "missing error code in JSON");
            }
            detail.to_owned()
        } else {
            let commands: Vec<_> = lines
                .iter()
                .filter(|line| line.starts_with("kr "))
                .map(String::as_str)
                .collect();
            assert_eq!(commands, [command], "wrong recovery command for {key}");
            runs[&format!("{key} messages")].join("\n")
        };
        assert!(
            message.contains(phrase) && message.contains(command),
            "missing recovery advice for {key}"
        );
        assert!(
            !message.contains("kr skill install") && !message.contains("do not echo this"),
            "unsafe recovery for {key}"
        );
        assert!(!lines.join("\n").contains("is ready") && !message.contains("is connected"));
    }
}

#[test]
fn an_unknown_install_outcome_requires_status_first() {
    check_agent_failure(
        "unknown",
        Call::SkillStatus(Agent::Codex).shows(),
        "outcome is unknown",
        Some("OUTCOME_UNKNOWN"),
    );
}

#[test]
fn an_unsupported_install_requires_a_host_restart_or_update() {
    check_agent_failure(
        "unsupported",
        Call::Restart.shows(),
        "update the host",
        Some("UNSUPPORTED_CAPABILITY"),
    );
}

#[test]
fn an_unreadable_install_failure_never_suggests_reinstallation() {
    for name in ["broken", "missing"] {
        check_agent_failure(
            name,
            Call::SkillStatus(Agent::Codex).shows(),
            "could not read",
            None,
        );
    }
}

#[test]
fn an_unconfirmed_install_names_both_choices_after_status() {
    let runs = closing_words_of_each_run(RECOVERY_OBSERVER);
    let report: serde_json::Value =
        serde_json::from_str(&runs["unconfirmed new"].join("\n")).expect("report");
    let agents = report["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|row| row["step"] == "agents")
        .expect("agents");
    let detail = agents["detail"].as_str().expect("recovery");
    assert!(
        stands_in_order(
            detail,
            &[
                "kr skill status --agent codex --scope user",
                "kr skill remove --agent codex --scope user",
                "kr skill install --agent codex --scope user"
            ]
        ),
        "missing choices after status"
    );
}

/// The sentence the terminals step says once it has made each new window a session.
const WINDOWS_ARE_SESSIONS: &str = "New terminal windows open as sessions; output is kept up to 7 days and your phone can open them.";

/// The command that installs Konsole's profile, which the stand-in's one program is.
const INSTALL_KONSOLE: &str = "kr host terminal-profile install konsole";

/// A stand-in whose host starts at sign-in, whose shell has its entry and where one terminal
/// program is found: what the terminals step reads before it installs anything.
fn terminals_ready() -> Stand {
    Stand::new()
        .holding("terminal-present")
        .holding("login")
        .holding("shell")
}

/// Runs the terminals step alone at the keyboard, on a Linux desktop with no battery.
fn terminals_run(stand: &Stand, record: &mut Record) -> Vec<(Step, Outcome)> {
    let world = World::new();
    let host = linux(&world, true, false);
    execute(&host, &only(&[Step::Terminals], false), stand, record)
}

#[test]
fn the_terminals_step_installs_the_profile_makes_the_default_and_says_so_once() {
    let stand = terminals_ready();
    let mut record = Record::default();
    let results = terminals_run(&stand, &mut record);
    assert!(
        matches!(outcome(&results, Step::Terminals), Outcome::Done),
        "{:?}",
        outcome(&results, Step::Terminals)
    );
    assert_eq!(
        stand.calls(),
        [
            Call::TerminalProfileStatus,
            Call::TerminalProfileInstall(ProfileTerminal::Konsole)
        ]
    );
    assert!(
        stand.said().iter().any(|line| line == WINDOWS_ARE_SESSIONS),
        "{:?}",
        stand.said()
    );
    assert!(record.holds(Step::Terminals));
    // A second run finds the default and installs nothing.
    let again = terminals_run(&stand, &mut record);
    assert!(
        matches!(outcome(&again, Step::Terminals), Outcome::AlreadyDone),
        "{:?}",
        outcome(&again, Step::Terminals)
    );
    assert_eq!(stand.actions().len(), 1, "no second install");
}

#[test]
fn a_host_that_cannot_meet_a_gate_before_the_install_gets_one_line_and_no_install() {
    for (facts, words) in [
        (
            &["terminal-present", "shell"][..],
            "needs the start at sign-in or at boot",
        ),
        // A start that is chosen is not a start at sign-in: neither a login item nor a boot start
        // stands, so the gate holds.
        (
            &["terminal-present", "shell", "startup"][..],
            "needs the start at sign-in or at boot",
        ),
        (
            &["terminal-present", "login"][..],
            "needs the startup entry of your shell: run `kr shell install`",
        ),
    ] {
        let stand = facts
            .iter()
            .fold(Stand::new(), |stand, fact| stand.holding(fact));
        let mut record = Record::default();
        let results = terminals_run(&stand, &mut record);
        assert!(
            matches!(outcome(&results, Step::Terminals), Outcome::NotNeeded),
            "{facts:?}: {:?}",
            outcome(&results, Step::Terminals)
        );
        assert_eq!(stand.calls(), [Call::TerminalProfileStatus], "{facts:?}");
        let said = stand.said();
        assert!(
            said.iter().any(|line| line.contains(words)),
            "{facts:?}: {said:?}"
        );
        assert!(
            !record.holds(Step::Terminals),
            "nothing was done: {facts:?}"
        );
    }
}

#[test]
fn the_terminals_step_with_no_program_found_does_nothing_and_says_nothing() {
    let stand = Stand::new().holding("login").holding("shell");
    let mut record = Record::default();
    let results = terminals_run(&stand, &mut record);
    assert!(matches!(
        outcome(&results, Step::Terminals),
        Outcome::NotNeeded
    ));
    assert_eq!(stand.calls(), [Call::TerminalProfileStatus]);
    assert!(stand.said().is_empty(), "{:?}", stand.said());
}

#[test]
fn a_program_that_runs_leaves_the_change_pending_and_the_step_by_hand_with_the_changed_flag() {
    let stand = terminals_ready().holding("terminal-running");
    let mut record = Record::default();
    let results = terminals_run(&stand, &mut record);
    let came = outcome(&results, Step::Terminals);
    let Outcome::ByHand(words) = came else {
        panic!("{came:?}");
    };
    assert!(
        words
            .said()
            .contains("Konsole is running, so the change is made when you quit it"),
        "{}",
        words.said()
    );
    assert!(came.changed(), "the profile is recorded as waiting");
    assert!(!came.unfinished(), "the closing keeps the ready line");
    assert!(record.holds(Step::Terminals), "recorded as done");
    // The next run finds the change waiting and installs nothing again.
    let again = terminals_run(&stand, &mut record);
    assert!(matches!(
        outcome(&again, Step::Terminals),
        Outcome::ByHand(_)
    ));
    assert!(!outcome(&again, Step::Terminals).changed());
    assert_eq!(stand.actions().len(), 1, "no second install");
}

#[test]
fn a_default_that_the_person_moved_away_is_kept() {
    let stand = terminals_ready()
        .holding("terminal-profile")
        .holding("terminal-made");
    let mut record = Record::default();
    let results = terminals_run(&stand, &mut record);
    assert!(
        matches!(outcome(&results, Step::Terminals), Outcome::Kept),
        "{:?}",
        outcome(&results, Step::Terminals)
    );
    assert_eq!(stand.calls(), [Call::TerminalProfileStatus]);
}

#[test]
fn a_gate_that_the_install_names_leaves_the_profile_written_with_no_default_and_says_which() {
    let stand = terminals_ready().holding("terminal-gate");
    let mut record = Record::default();
    let results = terminals_run(&stand, &mut record);
    let came = outcome(&results, Step::Terminals);
    let Outcome::ByHand(words) = came else {
        panic!("{came:?}");
    };
    let said = words.said();
    assert!(
        said.contains("Konsole: a trial session of your shell did not start"),
        "{said}"
    );
    assert!(said.contains(INSTALL_KONSOLE), "{said}");
    assert!(came.changed(), "the profile was written");
}

#[test]
fn a_step_that_an_earlier_setup_took_and_whose_profile_is_gone_is_left_off() {
    let stand = terminals_ready();
    let mut record = Record::default();
    record
        .steps
        .insert("terminals".to_owned(), "done".to_owned());
    let results = terminals_run(&stand, &mut record);
    let came = outcome(&results, Step::Terminals);
    let Outcome::LeftOff(words) = came else {
        panic!("{came:?}");
    };
    assert!(words.said().contains(INSTALL_KONSOLE), "{}", words.said());
    // The step knows that an earlier setup made profiles and that this program has none now: not
    // that this program was one of them, which a program installed after that setup was not.
    assert!(
        words
            .said()
            .contains("an earlier setup made profiles, and it has none now"),
        "{}",
        words.said()
    );
    assert!(!words.said().contains("set up before"), "{}", words.said());
    assert_eq!(stand.calls(), [Call::TerminalProfileStatus]);
}

/// A person who took one program's profile out and kept another's: setup leaves the first off and
/// installs nothing for it, whatever the second holds.
#[test]
fn a_program_whose_profile_was_taken_out_is_left_off_beside_one_whose_profile_stands() {
    let stand = terminals_ready().holding("terminal-second-default");
    let mut record = Record::default();
    record
        .steps
        .insert("terminals".to_owned(), "done".to_owned());
    let results = terminals_run(&stand, &mut record);
    let came = outcome(&results, Step::Terminals);
    let Outcome::LeftOff(words) = came else {
        panic!("{came:?}");
    };
    assert!(words.said().contains(INSTALL_KONSOLE), "{}", words.said());
    assert_eq!(
        stand.calls(),
        [Call::TerminalProfileStatus],
        "no install was made for the program that was turned off"
    );
}

#[test]
fn an_install_that_fails_fails_the_step_and_names_the_command() {
    let stand = terminals_ready().failing(INSTALL_KONSOLE);
    let mut record = Record::default();
    let results = terminals_run(&stand, &mut record);
    let came = outcome(&results, Step::Terminals);
    let Outcome::Failed(words) = came else {
        panic!("{came:?}");
    };
    assert!(words.said().contains(INSTALL_KONSOLE), "{}", words.said());
    assert!(came.fails());
}

#[test]
fn a_status_that_cannot_be_read_changes_nothing_and_names_the_status_command() {
    let stand = terminals_ready().unreadable("kr host terminal-profile status");
    let mut record = Record::default();
    let results = terminals_run(&stand, &mut record);
    assert!(
        matches!(outcome(&results, Step::Terminals), Outcome::CouldNotRead(_)),
        "{:?}",
        outcome(&results, Step::Terminals)
    );
    assert_eq!(stand.calls(), [Call::TerminalProfileStatus]);
}

#[test]
fn the_terminals_step_is_in_the_no_list_under_yes_and_json() {
    assert!(!Step::Terminals.default_yes());
    let stand = terminals_ready();
    let world = World::new();
    let host = linux(&world, true, false);
    let results = execute(
        &host,
        &only(&[Step::Terminals], true),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Terminals),
        Outcome::Declined
    ));
    assert!(stand.calls().is_empty(), "{:?}", stand.calls());
}
