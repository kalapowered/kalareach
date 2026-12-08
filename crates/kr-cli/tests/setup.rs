//! `kr setup`: what each step does, and what it never does.
//!
//! Every case works in a temporary home folder of its own and runs the steps against a stand-in for
//! the terminal and for this program's own commands. The stand-in records each line said, each
//! question asked and each command called, and starts nothing; no case writes a file outside its
//! own folder.

#![cfg(unix)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kr_cli::cli::SetupArguments;
use kr_cli::error::CliError;
use kr_cli::setup::path::{self, Added, Choice, Profile, Syntax};
use kr_cli::setup::plan::{Loaded, Outcome, Plan, Record, Step, Wrote, account_later, acted};
use kr_cli::setup::start::{Machine, battery_in, desktop_named};
use kr_cli::setup::steps::{Agent, Call, Environment, Host, Ran, Surface, TerminalId, execute};
use kr_cli::setup::{first_run, run_steps};
use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;
use kr_shell_integration::host::startup::HomeLayout;

/// What the stand-in saw, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Said(String),
    Asked(String, bool),
    Ran(Call),
    Paused(String),
    Attached(Call),
}

/// How the stand-in answers a question.
#[derive(Clone, Copy)]
enum Answers {
    /// The answer a bare return gives.
    Defaults,
    /// The same answer to every question.
    Always(bool),
    /// Yes to a question that holds one of these words, and no to every other.
    YesTo(&'static [&'static str]),
    /// Yes to a question that holds one of these words, and the answer a bare return gives to every
    /// other.
    YesToThenReturns(&'static [&'static str]),
}

/// What the person types while setup waits for a sign-in, and where it falls.
#[derive(Clone, Copy)]
enum Typed {
    /// An Enter during the slice: a surface that can ask the terminal takes it and ends the wait.
    EnterDuring,
    /// Text during the slice, with no Enter after it.
    TextDuring,
    /// An Enter after the slice has ended, before the next read: nothing takes it.
    EnterAfter,
}

/// The terminal and this program's own commands, recorded. The stand-in keeps a small world of
/// what the commands have done, so that a status command answers what an earlier install did.
struct Stand {
    events: RefCell<Vec<Event>>,
    world: RefCell<BTreeSet<String>>,
    failing: BTreeSet<&'static str>,
    exit: Option<i32>,
    terminals: Vec<&'static str>,
    answers: Answers,
    /// Whether `pause` ends with an Enter. False is the end of the input.
    enter: bool,
    /// The status commands, by the command that does their step again, that end with a failure.
    unreadable: BTreeSet<&'static str>,
    /// The status commands, by the same name, that end with success and say this document.
    replies: BTreeMap<&'static str, &'static str>,
    /// What the command that turns lingering on printed and how it ended, where a case gives it.
    enable: Option<Ran>,
    /// What `kr account show --json` answers, one answer to each read and the last one for every
    /// read after it. Where a case gives none, the stand-in answers from its world: signed out
    /// until a sign-in has run.
    account: Vec<Ran>,
    /// How many times `kr account show --json` was read.
    account_reads: Cell<usize>,
    /// The reading from which every read of `kr account show --json` hangs: it takes all the time
    /// it is given on the stand-in's clock, and fails at the end of it.
    account_hangs_from: usize,
    /// The time each read of `kr account show --json` was given.
    account_bounds: RefCell<Vec<Duration>>,
    /// Whether the stand-in can ask the terminal whether a line is ready. Where it cannot (the
    /// Windows build), an Enter never ends a wait.
    listens: bool,
    /// What the person types during the waits, by the slice of the wait that it falls in (the
    /// calls of `wait_or_enter`, counted from 0).
    typed: BTreeMap<usize, Typed>,
    /// How many slices of a wait the stand-in ran.
    slices: Cell<usize>,
    /// A line that was typed during a wait and that no wait and no question has read.
    line_in_queue: Cell<bool>,
    /// Text that was typed during a wait, with no Enter after it, and that no question has read.
    text_in_queue: Cell<bool>,
    /// Whether a question read what was typed during a wait.
    typed_reached_a_question: Cell<bool>,
    /// Whether the person presses Enter while the attached sign-in command runs.
    enter_while_attached: bool,
    /// The clock the stand-in gives the steps: where it started, and what the steps waited since.
    started: Instant,
    waited: Cell<Duration>,
    /// How many times a step waited: a case's own limit on a wait that has no end.
    waits: Cell<usize>,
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
    }
}

impl Stand {
    fn new(answers: Answers) -> Self {
        Self {
            events: RefCell::new(Vec::new()),
            world: RefCell::new(BTreeSet::new()),
            failing: BTreeSet::new(),
            exit: None,
            terminals: Vec::new(),
            answers,
            enter: true,
            unreadable: BTreeSet::new(),
            replies: BTreeMap::new(),
            enable: None,
            account: Vec::new(),
            account_reads: Cell::new(0),
            account_hangs_from: usize::MAX,
            account_bounds: RefCell::new(Vec::new()),
            listens: true,
            typed: BTreeMap::new(),
            slices: Cell::new(0),
            line_in_queue: Cell::new(false),
            text_in_queue: Cell::new(false),
            typed_reached_a_question: Cell::new(false),
            enter_while_attached: false,
            started: Instant::now(),
            waited: Cell::new(Duration::ZERO),
            waits: Cell::new(0),
        }
    }

    /// A stand-in whose `kr account show --json` answers these, one to each read.
    fn account_says(mut self, answers: Vec<Ran>) -> Self {
        self.account = answers;
        self
    }

    /// A stand-in whose reads of `kr account show --json` hang from the `read`th on.
    fn account_hanging_from(mut self, read: usize) -> Self {
        self.account_hangs_from = read;
        self
    }

    /// How many times `kr account show --json` was read.
    fn account_reads(&self) -> usize {
        self.account_reads.get()
    }

    /// The time each read of `kr account show --json` was given, in order.
    fn account_bounds(&self) -> Vec<Duration> {
        self.account_bounds.borrow().clone()
    }

    /// A stand-in whose person types `typed` in the `slice`th slice of the wait for a sign-in.
    fn typing_in_slice(mut self, slice: usize, typed: Typed) -> Self {
        self.typed.insert(slice, typed);
        self
    }

    /// A stand-in whose person presses Enter while the attached sign-in command runs.
    fn pressing_enter_while_attached(mut self) -> Self {
        self.enter_while_attached = true;
        self
    }

    /// A stand-in that cannot ask the terminal whether a line is ready.
    fn without_a_timed_read(mut self) -> Self {
        self.listens = false;
        self
    }

    /// Whether a question read what the person typed during a wait.
    fn typed_reached_a_question(&self) -> bool {
        self.typed_reached_a_question.get()
    }

    /// What the terminal's input gives the next question: says whether a line typed during a wait
    /// answers it by itself, and notes that a question read what was typed.
    fn read_the_queue(&self) -> bool {
        let line = self.line_in_queue.replace(false);
        let text = self.text_in_queue.replace(false);
        if line || text {
            self.typed_reached_a_question.set(true);
        }
        line
    }

    /// How long the steps waited on the stand-in's clock.
    fn waited(&self) -> Duration {
        self.waited.get()
    }

    /// Whether a sign-in was started, which only an attached `kr account sign-in` does.
    fn sign_in_started(&self) -> bool {
        self.attached().contains(&Call::AccountSignIn)
    }

    /// A stand-in whose status command for `retry` ends with success and says `document`.
    fn replying(mut self, retry: &'static str, document: &'static str) -> Self {
        self.replies.insert(retry, document);
        self
    }

    /// A stand-in whose status command for `retry` fails.
    fn unreadable(mut self, retry: &'static str) -> Self {
        self.unreadable.insert(retry);
        self
    }

    /// A stand-in whose input ends where setup waits for Enter.
    fn at_the_end_of_input(mut self) -> Self {
        self.enter = false;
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

    /// A stand-in whose attached command exits with `code`.
    fn exiting(mut self, code: i32) -> Self {
        self.exit = Some(code);
        self
    }

    fn with_terminal(mut self, terminal: &'static str) -> Self {
        self.terminals.push(terminal);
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

    fn pauses(&self) -> usize {
        self.events
            .borrow()
            .iter()
            .filter(|event| matches!(event, Event::Paused(_)))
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
                        | Call::ProfileStatus
                        | Call::PowerShow
                        | Call::LoginItemStatus
                        | Call::LingerStatus
                        | Call::AccountShow
                )
            })
            .collect()
    }

    fn questions(&self) -> usize {
        self.events
            .borrow()
            .iter()
            .filter(|event| matches!(event, Event::Asked(..)))
            .count()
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
        }
    }
}

impl Surface for Stand {
    fn say(&self, line: &Shown) {
        self.events.borrow_mut().push(Event::Said(line.to_string()));
    }

    fn confirm(&self, question: &Shown, default_yes: bool) -> bool {
        self.events
            .borrow_mut()
            .push(Event::Asked(question.to_string(), default_yes));
        self.read_the_queue();
        match self.answers {
            Answers::Defaults => default_yes,
            Answers::Always(answer) => answer,
            Answers::YesTo(words) => {
                let text = question.to_string();
                words.iter().any(|word| text.contains(word))
            }
            Answers::YesToThenReturns(words) => {
                let text = question.to_string();
                words.iter().any(|word| text.contains(word)) || default_yes
            }
        }
    }

    fn invoke_within(&self, call: &Call, bound: Duration) -> Ran {
        self.events.borrow_mut().push(Event::Ran(call.clone()));
        let status = matches!(
            call,
            Call::ShellStatus
                | Call::StartupShow
                | Call::SkillStatus(_)
                | Call::ProfileStatus
                | Call::AccountShow
        );
        if status && self.unreadable.contains(call.retry()) {
            return Ran::default();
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
                    output: Vec::new(),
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
                    r#","definition":{"boot":true,"boot_enabled":true}"#
                } else if done("boot-unenabled") {
                    // The record has the choice and the manager does not say the unit is enabled.
                    r#","definition":{"boot":true,"boot_enabled":false}"#
                } else {
                    ""
                };
                self.answer(format!(
                    r#"{{"ok":true,"environment_id":"x","startup":{{"controller":{controller},"source":"{source}","document":"/x","document_state":"{document_state}","revision":"{revision}"{boot_start}{definition}}}}}"#
                ))
            }
            Call::StartupStandalone => make("startup".to_owned()),
            Call::NetworkJoin => make("network".to_owned()),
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
                self.answer(format!(
                    r#"{{"ok":{},"status":{{"installed":{installed},"drift":[{drift}]}}}}"#,
                    installed && !gap && !damaged
                ))
            }
            Call::SkillInstall(agent) => make(agent.id().to_owned()),
            Call::ProfileStatus => {
                let listed: Vec<String> = self
                    .terminals
                    .iter()
                    .map(|terminal| {
                        format!(
                            r#"{{"terminal":"{terminal}","installed":true,"profile":"{}"}}"#,
                            if done(terminal) { "default" } else { "none" }
                        )
                    })
                    .collect();
                self.answer(format!(
                    r#"{{"ok":true,"terminals":[{}]}}"#,
                    listed.join(",")
                ))
            }
            Call::ProfileInstall(terminal) => make(terminal.as_str().to_owned()),
            Call::Pair => make("pair".to_owned()),
            // One answer to each read: the case's own, or the world's (a sign-in has run or not).
            Call::AccountShow => {
                let read = self.account_reads.get();
                self.account_reads.set(read + 1);
                // A loop over the product's answers has a count limit of its own: after this many
                // readings the stand-in says the sign-in ended, so that a wait with no bound ends
                // here and fails the case at what it observed.
                if read >= 400 {
                    return account_document("signed_out");
                }
                // A read ends at its bound where that is sooner than the two minutes that every
                // command has: the words of the surface's own contract.
                let bound = bound.min(Duration::from_secs(120));
                self.account_bounds.borrow_mut().push(bound);
                // A read that hangs takes all the time it is given, and fails at the end of it.
                if read >= self.account_hangs_from {
                    self.waited.set(self.waited.get() + bound);
                    return Ran::default();
                }
                match self.account.get(read).or_else(|| self.account.last()) {
                    Some(answer) => answer.clone(),
                    None if done("signed-in") => account_document("signed_in"),
                    None => account_document("signed_out"),
                }
            }
            Call::AccountSignIn => make("signed-in".to_owned()),
            Call::Restart => make("daemon".to_owned()),
            Call::PowerShow => {
                if done("daemon") {
                    let setting = if done("power") { "mains_only" } else { "off" };
                    self.answer(format!(
                        r#"{{"ok":true,"power":{{"setting":"{setting}"}}}}"#
                    ))
                } else {
                    Ran::default()
                }
            }
            Call::PowerMains | Call::PowerBattery => make("power".to_owned()),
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
        }
    }

    fn act(&self, call: &Call) -> bool {
        self.invoke(call).ok
    }

    fn pause(&self, prompt: &Shown) -> bool {
        self.events
            .borrow_mut()
            .push(Event::Paused(prompt.to_string()));
        // A line that stands in the terminal's input answers the pause by itself.
        self.read_the_queue() || self.enter
    }

    fn attach(&self, call: &Call) -> Option<i32> {
        self.events.borrow_mut().push(Event::Attached(call.clone()));
        let code = self
            .exit
            .unwrap_or_else(|| i32::from(self.failing.contains(call.retry())));
        // A sign-in that went well is a sign-in that stands for the reads after it.
        if *call == Call::AccountSignIn && code == 0 {
            self.world.borrow_mut().insert("signed-in".to_owned());
        }
        // The person pressed Enter while the command ran, and nothing read it.
        if *call == Call::AccountSignIn && self.enter_while_attached {
            self.line_in_queue.set(true);
        }
        Some(code)
    }

    fn now(&self) -> Instant {
        self.started + self.waited.get()
    }

    fn wait(&self, span: Duration) {
        let waits = self.waits.get() + 1;
        // A wait that never ends fails the case here, long before it could take real time.
        assert!(waits <= 1_000, "the step waits without end");
        self.waits.set(waits);
        self.waited.set(self.waited.get() + span);
    }

    fn enter_ends_waits(&self) -> bool {
        self.listens
    }

    fn wait_or_enter(&self, span: Duration) -> bool {
        let slice = self.slices.get();
        self.slices.set(slice + 1);
        let typed = self.typed.get(&slice).copied();
        match typed {
            Some(Typed::EnterDuring) => self.line_in_queue.set(true),
            Some(Typed::TextDuring) => self.text_in_queue.set(true),
            Some(Typed::EnterAfter) | None => {}
        }
        // A surface that asks the terminal takes a line that stands in it at once; any other
        // leaves it there.
        if self.listens && self.line_in_queue.replace(false) {
            return true;
        }
        self.wait(span);
        if matches!(typed, Some(Typed::EnterAfter)) {
            self.line_in_queue.set(true);
        }
        false
    }

    fn discard_typed(&self) {
        self.line_in_queue.set(false);
        self.text_in_queue.set(false);
    }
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
            environment: Environment::Recorded,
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
    let first = execute(&host, &yes(), &Stand::new(Answers::Defaults), &mut record);
    assert!(matches!(outcome(&first, Step::Path), Outcome::Done));
    let after_first = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(count(&after_first, path::BEGIN), 1, "{after_first}");
    assert_eq!(count(&after_first, path::END), 1, "{after_first}");
    let second = execute(&host, &yes(), &Stand::new(Answers::Defaults), &mut record);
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
    execute(
        &host,
        &yes(),
        &Stand::new(Answers::Defaults),
        &mut Record::default(),
    );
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
    let results = execute(
        &host,
        &yes(),
        &Stand::new(Answers::Defaults),
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    assert_eq!(fs::read_to_string(&target).expect("the file"), ORIGINAL);

    // A folder that leads out of home is not followed either, and nothing is made below it.
    let world = World::new();
    let away = world.outside().join("config");
    fs::create_dir_all(&away).expect("a folder");
    symlink(&away, world.home().join(".config")).expect("a link");
    let mut host = world.with_everything();
    host.shell = Some("fish".to_owned());
    let results = execute(
        &host,
        &yes(),
        &Stand::new(Answers::Defaults),
        &mut Record::default(),
    );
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
    let added = path::add(&profile, &world.home(), Path::new("/opt/kr/bin")).expect("added");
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
    assert!(path::add(&profile, &world.home(), Path::new("/opt/k\"r")).is_err());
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
    let stand = Stand::new(Answers::Always(false));
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Declined),
        "the step asks: {:?}",
        outcome(&results, Step::Path)
    );
    let asked = stand
        .events
        .borrow()
        .iter()
        .find_map(|event| match event {
            Event::Asked(question, _) if question.contains("search path") => Some(question.clone()),
            _ => None,
        })
        .expect("the question of the step");
    assert!(
        asked.contains("this terminal already finds this kr"),
        "{asked}"
    );
    assert!(!world.zshrc().exists(), "no profile is made by a no");
    // Under --yes the block is written all the same.
    let results = execute(
        &host,
        &yes(),
        &Stand::new(Answers::Defaults),
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Path), Outcome::Done));
    let written = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(count(&written, path::BEGIN), 1, "{written}");
}

#[test]
fn a_block_for_another_folder_is_not_this_installations_block() {
    let world = World::new();
    let host = world.with_everything();
    let other = Path::new("/opt/other/bin");
    let profile = zshrc_profile(&world);
    path::add(&profile, &world.home(), other).expect("the block of another folder");
    let before = fs::read(world.zshrc()).expect("the profile");
    let stand = Stand::new(Answers::Defaults);
    let results = run_yes(&host, &stand);
    assert!(
        matches!(outcome(&results, Step::Path), Outcome::Pending(_)),
        "a block for another folder is not this one: {:?}",
        outcome(&results, Step::Path)
    );
    let Outcome::Pending(words) = outcome(&results, Step::Path) else {
        panic!("{:?}", outcome(&results, Step::Path));
    };
    let words = words.to_string();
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
    let results = run_yes(&host, &Stand::new(Answers::Defaults));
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
    let stand = Stand::new(Answers::Defaults);
    let results = run_yes(&host, &stand);
    let Outcome::Pending(words) = outcome(&results, Step::Path) else {
        panic!("{:?}", outcome(&results, Step::Path));
    };
    let words = words.to_string();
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
    let terminal = TerminalId::parse("iterm2").expect("an identifier");
    let table = [
        (Call::ShellStatus, "shell status --json"),
        (Call::ShellInstall, "shell install"),
        (Call::StartupShow, "host startup --json"),
        (Call::StartupStandalone, "host startup --set standalone"),
        (Call::NetworkJoin, "host network --join"),
        (
            Call::SkillStatus(Agent::ClaudeCode),
            "skill status --agent claude-code --scope user --json",
        ),
        (
            Call::SkillInstall(Agent::ClaudeCode),
            "skill install --agent claude-code --scope user",
        ),
        (
            Call::SkillInstall(Agent::Codex),
            "skill install --agent codex --scope user",
        ),
        (Call::Pair, "pair"),
        (Call::AccountShow, "account show --json"),
        (Call::AccountSignIn, "account sign-in"),
        (Call::ProfileStatus, "host terminal-profile status --json"),
        (
            Call::ProfileInstall(terminal),
            "host terminal-profile install iterm2",
        ),
        (Call::Restart, "host restart"),
        (Call::PowerShow, "host power --json"),
        (Call::PowerMains, "host power --set mains_only"),
        (Call::PowerBattery, "host power --set battery_too"),
        (Call::LoginItemStatus, "host login-item status --json"),
        (Call::LoginItemInstall, "host login-item install"),
        (Call::StartupBoot, "host startup --set service --boot"),
        (Call::LingerStatus, "host linger --json"),
        (Call::LingerEnable, "host linger --enable --json"),
    ];
    for (call, words) in table {
        assert_eq!(call.arguments().join(" "), words, "{call:?}");
    }
}

#[test]
fn each_step_runs_the_fixed_list_of_its_step() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Always(true)).with_terminal("iterm2");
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
            // The boot step and the lingering step each read the start.
            "host startup --json",
            "host startup --json",
            "skill status --agent claude-code --scope user --json",
            "skill install --agent claude-code --scope user",
            "skill status --agent codex --scope user --json",
            "skill install --agent codex --scope user",
            "host terminal-profile status --json",
            "host terminal-profile install iterm2",
            // The sign-in reads where it stands, runs attached, and reads how it ended.
            "account show --json",
            "account show --json",
        ]
    );
}

#[test]
fn a_terminal_name_is_checked() {
    for bad in ["", "../evil", "a b", "ITerm", "-x", "a;b", &"a".repeat(33)] {
        assert!(TerminalId::parse(bad).is_none(), "{bad}");
    }
    for good in ["iterm2", "gnome-terminal", "apple_terminal", "ptyxis"] {
        assert!(TerminalId::parse(good).is_some(), "{good}");
    }
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Always(true)).with_terminal("../evil");
    execute(&host, &asking(), &stand, &mut Record::default());
    assert!(
        stand
            .actions()
            .iter()
            .all(|call| !matches!(call, Call::ProfileInstall(_))),
        "{:?}",
        stand.actions()
    );
}

#[test]
fn root_changes_nothing_and_says_so() {
    let world = World::new();
    let mut host = world.with_everything();
    host.root = true;
    let stand = Stand::new(Answers::Defaults).with_terminal("iterm2");
    let mut record = Record::default();
    let results = execute(&host, &yes(), &stand, &mut record);
    assert!(
        stand.calls().is_empty(),
        "no command runs: {:?}",
        stand.calls()
    );
    assert!(stand.attached().is_empty() && stand.pauses() == 0);
    assert_eq!(stand.questions(), 0);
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
    let stand = Stand::new(Answers::Defaults);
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
        let stand = Stand::new(Answers::Always(true)).with_terminal("iterm2");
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
            Call::ProfileStatus | Call::ProfileInstall(_) => step == Step::Terminal,
            Call::Pair => step == Step::Pair,
            Call::AccountShow | Call::AccountSignIn => step == Step::Account,
            Call::Restart => step == Step::Start,
            Call::PowerMains | Call::PowerBattery => step == Step::Power,
            Call::LoginItemStatus | Call::LoginItemInstall => step == Step::Login,
            Call::StartupBoot => step == Step::Boot,
            Call::LingerStatus | Call::LingerEnable => step == Step::Linger,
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
    let stand = Stand::new(Answers::Always(true));
    execute(
        &world.with_everything(),
        &skipping(&everything),
        &stand,
        &mut Record::default(),
    );
    assert!(stand.calls().is_empty() && stand.attached().is_empty());
    assert_eq!(stand.questions(), 0);
    assert!(!world.zshrc().exists());
}

#[test]
fn a_name_that_is_not_a_step_is_refused() {
    let names = vec!["pathh".to_owned()];
    assert!(Plan::new(&names, false).is_err());
}

#[test]
fn yes_does_what_the_default_answers_do() {
    let world = World::new();
    let host = world.with_everything();
    let by_yes = Stand::new(Answers::Defaults).with_terminal("iterm2");
    execute(&host, &yes(), &by_yes, &mut Record::default());
    assert_eq!(by_yes.questions(), 0, "--yes asks nothing");

    let world = World::new();
    let host = world.with_everything();
    let by_questions = Stand::new(Answers::Defaults).with_terminal("iterm2");
    execute(&host, &asking(), &by_questions, &mut Record::default());
    assert!(by_questions.questions() > 0);
    assert_eq!(by_yes.actions(), by_questions.actions());
    assert!(
        by_yes
            .actions()
            .iter()
            .all(|call| !matches!(call, Call::ProfileInstall(_))),
        "a step whose default is no does not run under --yes: {:?}",
        by_yes.actions()
    );
    assert!(by_yes.actions().contains(&Call::ShellInstall));
}

#[test]
fn a_second_run_changes_nothing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Defaults);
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
fn each_step_says_what_it_does_before_it_acts() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Always(true));
    execute(&host, &asking(), &stand, &mut Record::default());
    let events = stand.events.borrow();
    let first_action = |step: Step| {
        events.iter().position(|event| match event {
            Event::Asked(..) => false,
            Event::Ran(call) => match call {
                Call::ShellStatus | Call::ShellInstall => step == Step::Shell,
                Call::StartupStandalone => step == Step::Startup,
                Call::NetworkJoin => step == Step::Network,
                Call::SkillStatus(_) | Call::SkillInstall(_) => step == Step::Agents,
                Call::ProfileStatus | Call::ProfileInstall(_) => step == Step::Terminal,
                Call::Pair => step == Step::Pair,
                Call::AccountShow | Call::AccountSignIn => step == Step::Account,
                Call::Restart => step == Step::Start,
                Call::PowerMains | Call::PowerBattery => step == Step::Power,
                Call::LoginItemStatus | Call::LoginItemInstall => step == Step::Login,
                Call::StartupBoot => step == Step::Boot,
                Call::LingerStatus | Call::LingerEnable => step == Step::Linger,
                // Read by more than one step.
                Call::StartupShow | Call::PowerShow => false,
            },
            Event::Said(_) | Event::Paused(_) | Event::Attached(_) => false,
        })
    };
    for step in [
        Step::Shell,
        Step::Startup,
        Step::Network,
        Step::Agents,
        Step::Terminal,
    ] {
        let said = events
            .iter()
            .position(|event| matches!(event, Event::Said(line) if line.contains(step.does())))
            .unwrap_or_else(|| panic!("{} is never said", step.id()));
        let acted = first_action(step).unwrap_or_else(|| panic!("{} never acts", step.id()));
        assert!(
            said < acted,
            "{} acts before it says what it does",
            step.id()
        );
    }
}

#[test]
fn a_network_that_cannot_be_joined_is_pending_and_the_run_goes_on() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Defaults).failing("kr host network --join");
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
    let stand = Stand::new(Answers::Defaults).failing("kr shell install");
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
fn nothing_that_starts_the_host_by_itself_or_changes_power_is_enabled_without_a_yes() {
    for step in [Step::Login, Step::Boot, Step::Linger, Step::Power] {
        assert!(!step.default_yes(), "{} has the answer no", step.id());
    }
    let world = World::new();
    let mut host = world.with_everything();
    host.machine = Machine {
        battery: true,
        desktop: true,
        remote: false,
        uid: 1000,
    };
    // First a host that has chosen the directory for its keys, so that the boot question shows;
    // then one whose boot start is chosen and lingering is off, so that the lingering question
    // shows. Every question that can enable something is asked, and its default is no.
    for held in [&["keys-directory"][..], &["keys-directory", "boot"][..]] {
        let make = |answers| {
            held.iter()
                .fold(Stand::new(answers), |stand, fact| stand.holding(fact))
        };
        let by_yes = make(Answers::Defaults);
        execute(&host, &yes(), &by_yes, &mut Record::default());
        let by_return = make(Answers::Defaults);
        execute(&host, &asking(), &by_return, &mut Record::default());
        assert_eq!(by_yes.questions(), 0, "--yes asks nothing");
        for stand in [&by_yes, &by_return] {
            assert!(
                !stand.actions().iter().any(|call| matches!(
                    call,
                    Call::LoginItemInstall
                        | Call::StartupBoot
                        | Call::LingerEnable
                        | Call::PowerMains
                        | Call::PowerBattery
                )),
                "no default answer enables anything: {:?}",
                stand.actions()
            );
        }
        let enabling: Vec<(String, bool)> = by_return
            .events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Event::Asked(question, default_yes)
                    if ["sign in", "system starts", "lingering", "awake"]
                        .iter()
                        .any(|word| question.contains(word)) =>
                {
                    Some((question.clone(), *default_yes))
                }
                _ => None,
            })
            .collect();
        assert!(
            enabling.len() >= 3,
            "the login, the boot or lingering, and the power question are all asked: {enabling:?}"
        );
        assert!(
            enabling.iter().all(|(_, default_yes)| !default_yes),
            "every question that can enable something has the answer no: {enabling:?}"
        );
    }
}

/// The plan that runs only `kept`, asking each question.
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
        let stand = fact.map_or_else(
            || Stand::new(Answers::Always(true)),
            |fact| Stand::new(Answers::Always(true)).holding(fact),
        );
        let results = execute(
            &host,
            &only(&[Step::Boot], false),
            &stand,
            &mut Record::default(),
        );
        let boot = outcome(&results, Step::Boot);
        let started = stand.calls().contains(&Call::StartupBoot);
        assert_eq!(started, offered, "{fact:?}: {:?}", stand.calls());
        assert_eq!(stand.questions(), usize::from(offered), "{fact:?}");
        assert_eq!(
            matches!(boot, Outcome::Pending(_)),
            pending,
            "{fact:?}: {boot:?}"
        );
        assert_eq!(matches!(boot, Outcome::Done), offered, "{fact:?}: {boot:?}");
    }
    // macOS has no boot start and the record is not read at all.
    let mut mac = linux(&world, true, false);
    mac.macos = true;
    let stand = Stand::new(Answers::Always(true)).holding("keys-directory");
    let results = execute(
        &mac,
        &only(&[Step::Boot], false),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Boot), Outcome::NotNeeded));
    assert!(stand.calls().is_empty() && stand.questions() == 0);
}

#[test]
fn staying_awake_is_asked_only_with_a_battery() {
    let world = World::new();
    let stand = Stand::new(Answers::Always(true)).holding("daemon");
    let results = execute(
        &linux(&world, false, false),
        &only(&[Step::Power], false),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Power), Outcome::NotNeeded));
    assert!(stand.calls().is_empty() && stand.questions() == 0);

    // With a battery and no daemon that answers, nothing is asked and nothing is set.
    let stand = Stand::new(Answers::Always(true));
    let results = execute(
        &linux(&world, false, true),
        &only(&[Step::Power], false),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Power),
        Outcome::Pending(_)
    ));
    assert_eq!(stand.questions(), 0);
    assert!(
        !stand.calls().contains(&Call::PowerMains) && !stand.calls().contains(&Call::PowerBattery)
    );

    // A setting that is already chosen is left alone.
    let stand = Stand::new(Answers::Always(true))
        .holding("daemon")
        .holding("power");
    let results = execute(
        &linux(&world, false, true),
        &only(&[Step::Power], false),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Power),
        Outcome::AlreadyDone
    ));
    assert_eq!(stand.questions(), 0);
}

#[test]
fn power_changes_only_after_a_yes_and_to_the_chosen_value() {
    let world = World::new();
    let host = linux(&world, false, true);
    let power_calls = |answers: Answers, yes_plan: bool| {
        let stand = Stand::new(answers).holding("daemon");
        let results = execute(
            &host,
            &only(&[Step::Power], yes_plan),
            &stand,
            &mut Record::default(),
        );
        let changes: Vec<Call> = stand
            .calls()
            .into_iter()
            .filter(|call| matches!(call, Call::PowerMains | Call::PowerBattery))
            .collect();
        (
            changes,
            stand.questions(),
            matches!(outcome(&results, Step::Power), Outcome::Declined),
        )
    };
    // No: nothing is set, and the second question is never asked.
    let (changes, questions, declined) = power_calls(Answers::Always(false), false);
    assert!(changes.is_empty() && declined, "{changes:?}");
    assert_eq!(questions, 1);
    // The bare return and `--yes` are no.
    let (changes, questions, declined) = power_calls(Answers::Defaults, false);
    assert!(
        changes.is_empty() && declined && questions == 1,
        "{changes:?}"
    );
    let (changes, questions, declined) = power_calls(Answers::Defaults, true);
    assert!(
        changes.is_empty() && declined && questions == 0,
        "{changes:?}"
    );
    // Yes to the first question only: mains power.
    let (changes, questions, _) = power_calls(Answers::YesTo(&["Keep this computer awake"]), false);
    assert_eq!(changes, [Call::PowerMains]);
    assert_eq!(questions, 2);
    // Yes to both: the battery too.
    let (changes, _, _) = power_calls(
        Answers::YesTo(&["Keep this computer awake", "on its battery"]),
        false,
    );
    assert_eq!(changes, [Call::PowerBattery]);
}

#[test]
fn a_bare_return_at_the_battery_question_keeps_the_battery_out() {
    let world = World::new();
    let host = linux(&world, false, true);
    let stand =
        Stand::new(Answers::YesToThenReturns(&["Keep this computer awake"])).holding("daemon");
    let _ = execute(
        &host,
        &only(&[Step::Power], false),
        &stand,
        &mut Record::default(),
    );
    let changes: Vec<Call> = stand
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::PowerMains | Call::PowerBattery))
        .collect();
    assert_eq!(
        changes,
        [Call::PowerMains],
        "a bare return at the battery question set the power for battery too"
    );
    assert_eq!(stand.questions(), 2);
}

#[test]
fn lingering_is_asked_only_where_the_boot_start_is_chosen() {
    let world = World::new();
    let linger = |desktop: bool, held: &[&str], answers: Answers, macos: bool| {
        let mut host = linux(&world, desktop, false);
        host.macos = macos;
        let stand = held
            .iter()
            .fold(Stand::new(answers), |stand, fact| stand.holding(fact));
        let results = execute(
            &host,
            &only(&[Step::Linger], false),
            &stand,
            &mut Record::default(),
        );
        let outcome = format!("{:?}", outcome(&results, Step::Linger));
        (outcome, stand.questions(), stand.calls())
    };
    // No boot start, no question and no read of lingering.
    let (outcome, questions, calls) =
        linger(false, &["keys-directory"], Answers::Always(true), false);
    assert_eq!(outcome, "NotNeeded");
    assert_eq!(questions, 0);
    assert!(!calls.contains(&Call::LingerStatus) && !calls.contains(&Call::LingerEnable));
    // macOS has no lingering.
    let (outcome, questions, _) = linger(true, &["boot"], Answers::Always(true), true);
    assert_eq!((outcome.as_str(), questions), ("NotNeeded", 0));
    // A boot start is chosen: asked, on a server and on a desktop host alike; the default is no.
    for desktop in [false, true] {
        let (outcome, questions, calls) = linger(desktop, &["boot"], Answers::Defaults, false);
        assert_eq!(
            (outcome.as_str(), questions),
            ("Declined", 1),
            "desktop {desktop}"
        );
        assert!(calls.contains(&Call::LingerStatus) && !calls.contains(&Call::LingerEnable));
        let (outcome, _, calls) = linger(desktop, &["boot"], Answers::Always(true), false);
        assert_eq!(outcome, "Done", "desktop {desktop}");
        assert!(calls.contains(&Call::LingerEnable));
    }
    // Already on: left alone, no question.
    let (outcome, questions, calls) =
        linger(false, &["boot", "linger"], Answers::Always(true), false);
    assert_eq!((outcome.as_str(), questions), ("AlreadyDone", 0));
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
                // This case's own child, not collected yet.
                let _ = child.kill();
                let _ = child.wait();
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
        let stand = Stand::new(Answers::Always(true))
            .holding("boot")
            .enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Linger], false),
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
        let stand = Stand::new(Answers::Always(true))
            .holding("boot")
            .enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Linger], false),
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
        let stand = Stand::new(Answers::Always(true))
            .holding("boot")
            .enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Linger], false),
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
    let stand = Stand::new(Answers::Always(true))
        .holding("boot")
        .enabling(refused);
    let results = execute(
        &host,
        &only(&[Step::Linger], false),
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
        let stand = Stand::new(Answers::Always(true))
            .holding("boot")
            .enabling(ran);
        let results = execute(
            &host,
            &only(&[Step::Linger], false),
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
    let stand = Stand::new(Answers::Always(true))
        .holding("boot")
        .failing("kr host linger --enable");
    let results = execute(
        &host,
        &only(&[Step::Linger], false),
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
fn where_no_user_manager_answers_the_boot_step_says_nothing_to_do_and_asks_nothing() {
    let world = World::new();
    let host = linux(&world, false, false);
    let stand = Stand::new(Answers::Always(true))
        .holding("keys-directory")
        .holding("no-manager");
    let results = execute(
        &host,
        &only(&[Step::Boot], false),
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
fn a_boot_start_that_the_manager_does_not_say_is_enabled_is_asked_for_again() {
    let world = World::new();
    let host = linux(&world, false, false);
    let held = |answers: Answers| {
        Stand::new(answers)
            .holding("keys-directory")
            .holding("boot-unenabled")
    };
    // With the person's yes the boot command runs again, and lingering is not offered before it.
    let stand = held(Answers::Always(true));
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
    // With a bare return (and under `--yes`) nothing runs.
    let stand = held(Answers::Defaults);
    let results = execute(
        &host,
        &only(&[Step::Boot, Step::Linger], false),
        &stand,
        &mut Record::default(),
    );
    assert!(!stand.calls().contains(&Call::StartupBoot));
    assert!(
        matches!(outcome(&results, Step::Boot), Outcome::Declined),
        "{:?}",
        outcome(&results, Step::Boot)
    );
    assert!(
        matches!(outcome(&results, Step::Linger), Outcome::NotNeeded),
        "lingering is offered only after a true enable: {:?}",
        outcome(&results, Step::Linger)
    );
}

#[test]
fn the_login_item_is_offered_on_a_desktop_and_a_mac_and_left_alone_where_it_stands() {
    let world = World::new();
    let ask = |desktop: bool, macos: bool, held: &[&str]| {
        let mut host = linux(&world, desktop, false);
        host.macos = macos;
        let stand = held
            .iter()
            .fold(Stand::new(Answers::Always(true)), |stand, fact| {
                stand.holding(fact)
            });
        let results = execute(
            &host,
            &only(&[Step::Login], false),
            &stand,
            &mut Record::default(),
        );
        (
            format!("{:?}", outcome(&results, Step::Login)),
            stand.questions(),
            stand.calls(),
            stand.said(),
        )
    };
    let (outcome, questions, calls, _) = ask(false, false, &[]);
    assert_eq!((outcome.as_str(), questions), ("NotNeeded", 0));
    assert!(calls.is_empty(), "a server has no login item: {calls:?}");
    let (outcome, questions, calls, _) = ask(true, false, &[]);
    assert_eq!((outcome.as_str(), questions), ("Done", 1));
    assert!(calls.contains(&Call::LoginItemInstall));
    let (outcome, questions, calls, said) = ask(true, true, &[]);
    assert_eq!((outcome.as_str(), questions), ("Done", 1));
    assert!(calls.contains(&Call::LoginItemInstall));
    assert!(
        said.iter()
            .any(|line| line.contains("only while someone is signed in")),
        "{said:?}"
    );
    let (outcome, questions, calls, _) = ask(true, true, &["login"]);
    assert_eq!((outcome.as_str(), questions), ("AlreadyDone", 0));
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
    let stand = Stand::new(Answers::Defaults);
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
    let whole = Stand::new(Answers::Defaults).holding("codex");
    let results = execute(&world.host(), &yes(), &whole, &mut Record::default());
    assert_eq!(installs(&whole), 0, "an agent that is whole is left alone");
    assert!(matches!(
        outcome(&results, Step::Agents),
        Outcome::AlreadyDone
    ));
    // Installed with a gap: the install is offered again, and it runs.
    let gap = Stand::new(Answers::Defaults)
        .holding("codex")
        .holding("drift-codex");
    execute(&world.host(), &yes(), &gap, &mut Record::default());
    assert_eq!(
        installs(&gap),
        1,
        "an agent with a gap gets the install again"
    );
}

/// How many times the stand-in was asked whether to connect an agent.
fn connection_questions(stand: &Stand) -> usize {
    stand
        .events
        .borrow()
        .iter()
        .filter(
            |event| matches!(event, Event::Asked(question, _) if question.contains("to KalaReach")),
        )
        .count()
}

/// The status of an agent that is not installed says `ok: false`, as the command does: that is no
/// answer that could not be read, and the step offers the connection.
#[test]
fn a_status_that_says_not_installed_with_ok_false_is_asked_to_connect() {
    let world = World::new();
    world.program("git");
    world.program("codex");
    let stand = Stand::new(Answers::Defaults);
    let results = execute(&world.host(), &asking(), &stand, &mut Record::default());
    assert_eq!(connection_questions(&stand), 1, "{:?}", stand.said());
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
    // The facts of the stand-in's world, and whether the step asks to connect the agent again.
    let states: [(&[&str], usize); 3] = [
        (&["codex"], 0),
        (&["codex", "drift-codex"], 1),
        (&["codex", "damaged-codex"], 1),
    ];
    for (facts, questions) in states {
        let world = World::new();
        world.program("git");
        world.program("codex");
        let mut stand = Stand::new(Answers::Defaults);
        for fact in facts {
            stand = stand.holding(fact);
        }
        let results = execute(&world.host(), &asking(), &stand, &mut Record::default());
        assert_eq!(connection_questions(&stand), questions, "{facts:?}");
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
        let stand = Stand::new(Answers::Defaults);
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
    let stand = Stand::new(Answers::Defaults);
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
    record.note(Step::Network, &Outcome::Declined);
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
    let stand = Stand::new(Answers::Always(true));
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert_eq!(
        stand.attached(),
        [Call::AccountSignIn, Call::Pair],
        "the sign-in and the pairing are attached"
    );
    assert!(
        !stand.calls().contains(&Call::Pair),
        "the pairing is never run through the runner that pipes: {:?}",
        stand.calls()
    );
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Done));
    assert_eq!(stand.pauses(), 1, "setup waits for Enter once");
    let events = stand.events.borrow();
    let said = |needle: &str| {
        events
            .iter()
            .position(|event| matches!(event, Event::Said(line) if line.contains(needle)))
            .unwrap_or_else(|| panic!("{needle} is never said"))
    };
    let paused = events
        .iter()
        .position(|event| matches!(event, Event::Paused(_)))
        .expect("a pause");
    let attached = events
        .iter()
        .position(|event| matches!(event, Event::Attached(Call::Pair)))
        .expect("the pairing is attached");
    assert!(
        said("https://reach.kala.to/tester") < paused,
        "the phone links show before the wait"
    );
    assert!(
        paused < attached,
        "setup waits before it starts the pairing"
    );
    drop(events);

    let failing = Stand::new(Answers::Always(true)).failing("kr pair");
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
        let stand = Stand::new(Answers::Always(true)).exiting(code);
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
        words.contains("may be") && words.contains("kr pair status"),
        "{words}"
    );
    // Every other code is a failure, with the plain words.
    for code in [2, 6, 8, 3] {
        let failed = pair_with(code);
        assert!(failed.fails(), "{code} fails");
        let words = failed.detail().expect("a detail").to_string();
        assert!(words.contains("did not finish"), "{words}");
    }
}

#[test]
fn yes_and_a_session_stop_before_the_pairing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Always(true));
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
    assert!(stand.attached().is_empty() && stand.pauses() == 0);

    let mut host = world.with_everything();
    host.in_session = true;
    let stand = Stand::new(Answers::Always(true));
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Pending(_)));
    assert!(stand.attached().is_empty() && stand.pauses() == 0);
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("outside every session")),
        "{:?}",
        stand.said()
    );
}

/// How many times the stand-in was asked whether to sign this computer in.
fn account_questions(stand: &Stand) -> usize {
    stand
        .events
        .borrow()
        .iter()
        .filter(|event| matches!(event, Event::Asked(question, _) if question.contains("KalaReach account")))
        .count()
}

/// The sentence that closes a run where the account step did not sign this computer in.
const AWAY_FROM_HOME: &str =
    "To use your phone away from your home network, run `kr account sign-in`.";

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
    assert!(Step::Account.asks() && Step::Account.default_yes());
}

#[test]
fn the_sign_in_starts_only_after_a_yes_from_a_person_who_can_answer() {
    let world = World::new();
    // `--yes` and `--json`: nobody is asked, and nothing starts.
    let stand = Stand::new(Answers::Always(true));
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
    assert_eq!(account_questions(&stand), 0);
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("stop before the sign-in"))
    );
    // Inside a KalaReach session: the same, whatever the answer would be.
    let mut host = world.with_everything();
    host.in_session = true;
    let stand = Stand::new(Answers::Always(true));
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(matches!(
        outcome(&results, Step::Account),
        Outcome::Pending(_)
    ));
    assert!(!stand.sign_in_started());
    assert_eq!(account_questions(&stand), 0);
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("outside every session"))
    );
    // A no: declined, and nothing starts.
    let stand = Stand::new(Answers::Always(false));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Account),
        Outcome::Declined
    ));
    assert_eq!(account_questions(&stand), 1);
    assert!(!stand.sign_in_started());
    // The control: a yes starts the sign-in, attached to the terminal, and it ends done.
    let stand = Stand::new(Answers::Always(true));
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert!(stand.sign_in_started());
    assert!(
        !stand.calls().contains(&Call::AccountSignIn),
        "it is never run through the runner that pipes"
    );
}

#[test]
fn a_computer_that_is_signed_in_is_not_asked_and_starts_no_sign_in() {
    let world = World::new();
    for plan in [asking(), yes()] {
        let stand = Stand::new(Answers::Always(true)).holding("signed-in");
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
        assert_eq!(account_questions(&stand), 0);
        assert!(!stand.sign_in_started());
        assert_eq!(stand.account_reads(), 1);
        assert!(
            stand
                .said()
                .iter()
                .any(|line| line.contains("signed in already"))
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
    let stand = Stand::new(Answers::Always(true))
        .account_says(vec![account_document("signed_in_without_the_right")]);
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
    assert_eq!(account_questions(&stand), 0);
    // In the wait: a sign-in that ends with the account and without the right is no 'done'.
    let stand = Stand::new(Answers::Always(true)).account_says(vec![
        account_document("signed_out"),
        account_document("signed_in_without_the_right"),
    ]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let words = words_of(&results);
    assert!(words.contains("kr host restart"), "{words}");
    assert!(stand.sign_in_started());
    // The words of a host that signs in nowhere name the restart too: its configuration may have
    // changed after it started.
    let stand =
        Stand::new(Answers::Always(true)).account_says(vec![account_document("unavailable")]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    let words = words_of(&results);
    assert!(words.contains("kr host restart"), "{words}");
}

#[test]
fn an_answer_of_the_account_command_that_cannot_be_read_is_never_a_sign_in_that_stands() {
    let said = |text: &str| Ran {
        ok: true,
        output: text.as_bytes().to_vec(),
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
        // Before the question: the step is not done yet, asks nothing and starts nothing.
        let stand = Stand::new(Answers::Always(true)).account_says(vec![answer.clone()]);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        // A command that failed has no daemon behind it: the host comes first. Any other answer
        // that is not the document is read as pending.
        let account = outcome(&results, Step::Account);
        assert!(
            matches!(account, Outcome::Pending(_) | Outcome::Blocked(_)) && !account.fails(),
            "{account:?}"
        );
        assert!(!stand.sign_in_started());
        assert_eq!(account_questions(&stand), 0);
        // After the sign-in started: it is no end, and it is never done. The wait goes on to its
        // bound.
        let stand = Stand::new(Answers::Always(true))
            .account_says(vec![account_document("signed_out"), answer.clone()]);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        let account = outcome(&results, Step::Account);
        assert!(matches!(account, Outcome::Pending(_)), "{account:?}");
        assert_eq!(stand.waited(), Duration::from_secs(300));
    }
}

#[test]
fn the_wait_for_the_sign_in_ends_when_it_stands_and_at_its_bound_when_it_does_not() {
    let world = World::new();
    // Signed in on the third reading of the wait: the wait ends at once, with done.
    let stand = Stand::new(Answers::Always(true)).account_says(vec![
        account_document("signed_out"),
        account_document("waiting_for_browser"),
        account_document("waiting_for_browser"),
        account_document("signed_in"),
    ]);
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert_eq!(
        stand.account_reads(),
        4,
        "one before the question and three in the wait"
    );
    assert_eq!(
        stand.waited(),
        Duration::from_secs(4),
        "two seconds between readings"
    );
    // No such answer: the wait ends at its bound, five minutes on the step's clock, with the words
    // that say what to run, and setup goes on to the pairing.
    let stand = Stand::new(Answers::Always(true)).account_says(vec![
        account_document("signed_out"),
        account_document("waiting_for_browser"),
    ]);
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
    let words = account.detail().expect("words").to_string();
    for needle in [
        "not finished",
        "still works until the host ends the sign-in",
        "kr account sign-in",
        "kr account show",
        "home network",
    ] {
        assert!(words.contains(needle), "{needle}: {words}");
    }
    assert_eq!(stand.waited(), Duration::from_secs(300));
    // A read every two seconds from the start, and none where the five minutes are spent.
    assert_eq!(stand.account_reads(), 1 + 150);
    assert!(
        matches!(outcome(&results, Step::Pair), Outcome::Done),
        "the pairing follows"
    );
    assert_eq!(stand.attached(), [Call::AccountSignIn, Call::Pair]);
    // A sign-in that ended without an account ends the wait at once, not done.
    for ending in ["signed_out", "ended"] {
        let stand = Stand::new(Answers::Always(true)).account_says(vec![
            account_document("signed_out"),
            account_document(ending),
        ]);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        assert!(
            matches!(outcome(&results, Step::Account), Outcome::Pending(_)),
            "{ending}"
        );
        assert_eq!(stand.waited(), Duration::ZERO, "{ending}");
        assert_eq!(stand.account_reads(), 2, "{ending}");
        assert!(
            matches!(outcome(&results, Step::Pair), Outcome::Done),
            "{ending}"
        );
    }
}

#[test]
fn a_sign_in_command_that_ends_without_success_is_followed_by_one_read() {
    let world = World::new();
    // The host says that no sign-in waits: nothing is claimed about whether one started, and no
    // wait follows.
    for after in [
        account_document("signed_out"),
        account_document("ended"),
        Ran::default(),
    ] {
        let stand = Stand::new(Answers::Always(true))
            .failing("kr account sign-in")
            .account_says(vec![account_document("signed_out"), after]);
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
        let words = account.detail().expect("words").to_string();
        assert!(words.contains("could not confirm"), "{words}");
        assert!(words.contains("kr account show"), "{words}");
        assert!(!words.contains("did not start"), "{words}");
        assert_eq!(stand.account_reads(), 2);
        assert_eq!(stand.waited(), Duration::ZERO);
    }
    // The host says that a sign-in waits or finishes: the page can still sign the host in, so
    // setup waits for it, as it does after a command that ended with success.
    for after in ["waiting_for_browser", "finishing"] {
        let stand = Stand::new(Answers::Always(true))
            .failing("kr account sign-in")
            .account_says(vec![
                account_document("signed_out"),
                account_document(after),
                account_document(after),
                account_document("signed_in"),
            ]);
        let results = execute(
            &world.with_everything(),
            &asking(),
            &stand,
            &mut Record::default(),
        );
        assert!(
            matches!(outcome(&results, Step::Account), Outcome::Done),
            "{after}"
        );
        assert_eq!(stand.account_reads(), 4, "{after}");
        assert_eq!(stand.waited(), Duration::from_secs(2), "{after}");
    }
}

#[test]
fn a_read_in_the_wait_gets_only_the_time_that_is_left_so_the_wait_ends_at_its_bound() {
    let world = World::new();
    // Every read of the wait takes all the time it is given. One read may take two minutes, and
    // the wait still ends at its five minutes: the last read gets only what is left.
    let stand = Stand::new(Answers::Always(true))
        .account_says(vec![account_document("signed_out")])
        .account_hanging_from(1);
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
    let bounds = stand.account_bounds();
    let minutes = |count: u64| Duration::from_secs(count * 60);
    assert!(
        bounds[1..].iter().all(|bound| *bound <= minutes(2)),
        "no read gets more than its own limit: {bounds:?}"
    );
    assert_eq!(
        bounds.last().copied(),
        Some(Duration::from_secs(56)),
        "the last read gets what is left: {bounds:?}"
    );
    assert_eq!(stand.waited(), minutes(5), "the wait ends at its bound");
}

#[test]
fn an_enter_ends_the_wait_as_not_done_yet_and_is_not_the_answer_to_the_next_question() {
    let world = World::new();
    // The person presses Enter in the third slice of the wait, and the input ends at the pairing's
    // pause: that Enter is not the pairing's answer, so the pairing does not start.
    let stand = Stand::new(Answers::Always(true))
        .account_says(vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
        ])
        .typing_in_slice(2, Typed::EnterDuring)
        .at_the_end_of_input();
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
    let words = account.detail().expect("words").to_string();
    for needle in [
        "still works until the host ends the sign-in",
        "kr account show",
    ] {
        assert!(words.contains(needle), "{needle}: {words}");
    }
    assert_eq!(
        stand.waited(),
        Duration::from_secs(4),
        "the wait ends at the Enter"
    );
    assert!(!stand.typed_reached_a_question());
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Pending(_)));
    assert_eq!(stand.attached(), [Call::AccountSignIn]);
}

#[test]
fn what_is_typed_during_the_wait_reaches_no_later_question() {
    let world = World::new();
    // Text with no Enter after it in the first slice, and a whole line after the second, which no
    // wait takes because the sign-in stands at the next read. The input ends at the pairing's
    // pause: neither answers it.
    let stand = Stand::new(Answers::Always(true))
        .account_says(vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
            account_document("waiting_for_browser"),
            account_document("signed_in"),
        ])
        .typing_in_slice(0, Typed::TextDuring)
        .typing_in_slice(1, Typed::EnterAfter)
        .at_the_end_of_input();
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert!(
        !stand.typed_reached_a_question(),
        "a question read what was typed during the wait"
    );
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Pending(_)));
    assert_eq!(stand.attached(), [Call::AccountSignIn]);
}

#[test]
fn an_enter_pressed_before_the_wait_does_not_end_it() {
    let world = World::new();
    let stand = Stand::new(Answers::Always(true))
        .account_says(vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
            account_document("signed_in"),
        ])
        .pressing_enter_while_attached();
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert!(matches!(outcome(&results, Step::Account), Outcome::Done));
    assert_eq!(stand.waited(), Duration::from_secs(2));
}

#[test]
fn the_line_before_the_wait_says_how_long_and_promises_an_enter_only_where_it_works() {
    let world = World::new();
    let said_line = |stand: &Stand| {
        stand
            .said()
            .into_iter()
            .find(|line| line.contains("Setup waits up to five minutes"))
            .expect("the line before the wait")
    };
    let run = |stand: &Stand, plan: &Plan| {
        execute(
            &world.with_everything(),
            plan,
            stand,
            &mut Record::default(),
        )
    };
    // Where the surface asks the terminal, the line says that Enter goes on, and the pairing.
    let stand = Stand::new(Answers::Always(true));
    run(&stand, &asking());
    let line = said_line(&stand);
    assert!(line.contains("pair your phone"), "{line}");
    assert!(
        line.contains("Press Enter to go on without waiting"),
        "{line}"
    );
    // With the pairing skipped the line does not name it.
    let stand = Stand::new(Answers::Always(true));
    run(&stand, &skipping(&["pair"]));
    assert!(!said_line(&stand).contains("pair"));
    // Where it cannot, the line promises no Enter, and an Enter does not end the wait: the wait
    // goes to its bound, and what was typed in it answers no later question.
    let stand = Stand::new(Answers::Always(true))
        .account_says(vec![
            account_document("signed_out"),
            account_document("waiting_for_browser"),
        ])
        .without_a_timed_read()
        .typing_in_slice(1, Typed::EnterDuring)
        .at_the_end_of_input();
    let results = run(&stand, &asking());
    let line = said_line(&stand);
    assert!(!line.contains("Enter"), "{line}");
    assert_eq!(stand.waited(), Duration::from_secs(300));
    assert!(matches!(
        outcome(&results, Step::Account),
        Outcome::Pending(_)
    ));
    assert!(!stand.typed_reached_a_question());
    assert!(matches!(outcome(&results, Step::Pair), Outcome::Pending(_)));
}

#[test]
fn the_sign_in_says_why_before_it_asks_and_names_the_case_of_no_display_only_there() {
    let world = World::new();
    // A desktop reached over a remote shell has the sentence too: its browser would open on the
    // screen of the computer, not where the person is.
    for (desktop, remote) in [(true, false), (false, false), (true, true), (false, true)] {
        let stand = Stand::new(Answers::Always(false));
        let mut host = linux(&world, desktop, false);
        host.machine.remote = remote;
        execute(
            &host,
            &only(&[Step::Account], false),
            &stand,
            &mut Record::default(),
        );
        let events = stand.events.borrow();
        let said_at = |needle: &str| {
            events
                .iter()
                .position(|event| matches!(event, Event::Said(line) if line.contains(needle)))
                .unwrap_or_else(|| panic!("{needle} is never said"))
        };
        let asked = events
            .iter()
            .position(|event| matches!(event, Event::Asked(..)))
            .expect("a question");
        assert!(said_at("through the KalaReach relay") < asked);
        assert!(said_at("serves a computer that is signed in") < asked);
        assert!(said_at("or prints the address to open") < asked);
        assert!(said_at("an email address and the code that the mail brings") < asked);
        let forward = events
            .iter()
            .any(|event| matches!(event, Event::Said(line) if line.contains("On a host with no display, forward the port")));
        assert_eq!(
            forward,
            !desktop || remote,
            "desktop: {desktop}, remote: {remote}"
        );
    }
}

/// What the closing words of a run hold of the account step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Closes {
    /// The sentence that names `kr account sign-in`: the sign-in can work as the next act.
    SignInSentence,
    /// The step's own words, which name the first thing to put right: the sign-in fails until then.
    FirstFix,
    /// Nothing of the account step: it is done.
    Nothing,
}

/// One end of the account step as a run: its name, what its closing words hold, the plan, the
/// stand-in and the change to the host.
type AccountRun = (&'static str, Closes, Plan, Stand, fn(&mut Host));

/// A host as it stands.
fn as_it_is(_: &mut Host) {}

/// A host on which no start has made an identity.
fn with_no_identity(host: &mut Host) {
    host.environment = Environment::Absent;
}

/// The ends that the account step can come to, each as a run of every step.
fn account_runs() -> Vec<AccountRun> {
    let said = |text: &str| Ran {
        ok: true,
        output: text.as_bytes().to_vec(),
    };
    vec![
        (
            "skipped",
            Closes::SignInSentence,
            skipping(&["account"]),
            Stand::new(Answers::Always(true)),
            as_it_is,
        ),
        (
            "declined",
            Closes::SignInSentence,
            asking(),
            Stand::new(Answers::Always(false)),
            as_it_is,
        ),
        // Under `--yes` the step starts nothing, so it is not done yet.
        (
            "yes",
            Closes::SignInSentence,
            yes(),
            Stand::new(Answers::Always(true)),
            as_it_is,
        ),
        (
            "unread",
            Closes::SignInSentence,
            asking(),
            Stand::new(Answers::Always(true)).account_says(vec![said("not a document")]),
            as_it_is,
        ),
        (
            "not-finished",
            Closes::SignInSentence,
            asking(),
            Stand::new(Answers::Always(true)).account_says(vec![
                account_document("signed_out"),
                account_document("waiting_for_browser"),
            ]),
            as_it_is,
        ),
        // The sign-in fails until the host runs, the configuration is right, or the relay's right
        // is there: the closing words name that first.
        (
            "no-daemon",
            Closes::FirstFix,
            asking(),
            Stand::new(Answers::Always(true)).account_says(vec![Ran::default()]),
            as_it_is,
        ),
        (
            "unavailable",
            Closes::FirstFix,
            asking(),
            Stand::new(Answers::Always(true)).account_says(vec![account_document("unavailable")]),
            as_it_is,
        ),
        (
            "withheld",
            Closes::FirstFix,
            asking(),
            Stand::new(Answers::Always(true))
                .account_says(vec![account_document("signed_in_withheld")]),
            as_it_is,
        ),
        (
            "no-relay-right",
            Closes::FirstFix,
            asking(),
            Stand::new(Answers::Always(true))
                .account_says(vec![account_document("signed_in_without_the_right")]),
            as_it_is,
        ),
        // Two of these ends, found in the middle of the wait: the sign-in began, and then the host
        // is signed in without the relay's right, or its configuration lets it sign in nowhere.
        (
            "no-relay-right-in-the-wait",
            Closes::FirstFix,
            asking(),
            Stand::new(Answers::Always(true)).account_says(vec![
                account_document("signed_out"),
                account_document("waiting_for_browser"),
                account_document("signed_in_without_the_right"),
            ]),
            as_it_is,
        ),
        (
            "unavailable-in-the-wait",
            Closes::FirstFix,
            asking(),
            Stand::new(Answers::Always(true)).account_says(vec![
                account_document("signed_out"),
                account_document("waiting_for_browser"),
                account_document("unavailable"),
            ]),
            as_it_is,
        ),
        (
            "no-identity",
            Closes::FirstFix,
            asking(),
            Stand::new(Answers::Always(false)),
            with_no_identity,
        ),
        (
            "signed-in",
            Closes::Nothing,
            asking(),
            Stand::new(Answers::Always(true)),
            as_it_is,
        ),
        (
            "already",
            Closes::Nothing,
            asking(),
            Stand::new(Answers::Always(true)).holding("signed-in"),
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
        let mut host = world.with_everything();
        edit(&mut host);
        let _completion = run_steps(&host, &plan, &stand, false);
    }
    println!("== end");
}

/// What the observer printed, line by line, for each run it names.
fn closing_words_of_each_run() -> BTreeMap<String, Vec<String>> {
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
            CLOSING_OBSERVER_TEST,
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
fn a_skipped_declined_or_pending_account_step_adds_the_sentence_to_the_closing_words() {
    // The rule that picks the sentence, from the outcomes of a run of the steps: the sentence that
    // names the sign-in only where it can work next, the step's own first fix where it cannot.
    let world = World::new();
    let mut own_words: BTreeMap<&str, String> = BTreeMap::new();
    for (name, closes, plan, stand, edit) in account_runs() {
        let mut host = world.with_everything();
        edit(&mut host);
        let results = execute(&host, &plan, &stand, &mut Record::default());
        let sentence = account_later(&results).map(|line| line.to_string());
        match closes {
            Closes::SignInSentence => {
                assert_eq!(sentence.as_deref(), Some(AWAY_FROM_HOME), "{name}")
            }
            Closes::Nothing => assert_eq!(sentence, None, "{name}"),
            Closes::FirstFix => {
                let blocked = outcome(&results, Step::Account);
                assert!(
                    matches!(blocked, Outcome::Blocked(_)),
                    "{name}: {blocked:?}"
                );
                let words = blocked.detail().expect("words").to_string();
                assert_eq!(sentence.as_deref(), Some(words.as_str()), "{name}");
                assert_ne!(sentence.as_deref(), Some(AWAY_FROM_HOME), "{name}");
                own_words.insert(name, words);
            }
        }
    }
    // The call that says it: the closing words that `run_steps` prints for each end of the step.
    let printed = closing_words_of_each_run();
    for (name, closes, _, _, _) in account_runs() {
        let words = printed
            .get(name)
            .unwrap_or_else(|| panic!("the observer ran {name}: {printed:?}"));
        let ending = words
            .iter()
            .position(|line| line == "Setup is done." || line.contains("step(s)"))
            .unwrap_or_else(|| panic!("the run {name} ended with closing words: {words:?}"));
        // The lines after what the run came to, that say something of the account step.
        let after = &words[ending + 1..];
        let said_after = |text: &str| after.iter().filter(|line| *line == text).count();
        match closes {
            Closes::SignInSentence => {
                assert_eq!(
                    said_after(AWAY_FROM_HOME),
                    1,
                    "{name} says it once: {words:?}"
                );
            }
            Closes::Nothing => {
                assert!(
                    !words.iter().any(|line| line == AWAY_FROM_HOME),
                    "the run {name} says it not: {words:?}"
                );
            }
            Closes::FirstFix => {
                let own = &own_words[name];
                assert_eq!(said_after(own), 1, "{name} says its own words: {words:?}");
                assert!(
                    !words.iter().any(|line| line == AWAY_FROM_HOME),
                    "the run {name} sends to the sign-in first: {words:?}"
                );
            }
        }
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
        let stand = Stand::new(Answers::Defaults);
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
        let first_step = words("1. ");
        assert!(address < stop && stop < first_step);
        assert!(
            events
                .iter()
                .take(first_step)
                .all(|event| matches!(event, Event::Said(_))),
            "nothing runs or asks before the words"
        );
    }
    host.root = true;
    let stand = Stand::new(Answers::Defaults);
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
        &Stand::new(Answers::Defaults),
        &mut Record::default(),
    );
    assert!(!marked(&host), "nothing ran, so no mark");
    // A step ran: the words were said once, and the mark stands.
    let ran = Stand::new(Answers::Defaults);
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
    let stand = Stand::new(Answers::Defaults);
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
fn the_writer_adds_the_block_once() {
    let world = World::new();
    fs::write(world.zshrc(), ORIGINAL).expect("a profile");
    let profile = zshrc_profile(&world);
    let directory = Path::new("/opt/kr/bin");
    let first = path::add(&profile, &world.home(), directory).expect("added");
    assert_eq!(first, Added::Written);
    let once = fs::read_to_string(world.zshrc()).expect("the profile");
    assert_eq!(count(&once, path::BEGIN), 1, "{once}");
    let again = path::add(&profile, &world.home(), directory).expect("added again");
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
    let results = run_yes(&world.with_everything(), &Stand::new(Answers::Defaults));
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
    let results = run_yes(&world.with_everything(), &Stand::new(Answers::Defaults));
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
    let results = run_yes(&host, &Stand::new(Answers::Defaults));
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
    let results = run_yes(&host, &Stand::new(Answers::Defaults));
    assert!(matches!(outcome(&results, Step::Path), Outcome::Done));
    for name in [".bashrc", ".bash_profile"] {
        let text = fs::read_to_string(world.home().join(name)).expect("a profile");
        assert_eq!(count(&text, path::BEGIN), 1, "{name}: {text}");
    }
    let again = run_yes(&host, &Stand::new(Answers::Defaults));
    assert!(matches!(outcome(&again, Step::Path), Outcome::AlreadyDone));
}

/// The words of the path step, where the shell reads no startup file that setup writes; nothing is
/// written in the home folder.
fn by_hand_words(shell: Option<&str>) -> (String, PathBuf) {
    let world = World::new();
    let mut host = world.with_everything();
    host.shell = shell.map(str::to_owned);
    let stand = Stand::new(Answers::Defaults);
    let results = run_yes(&host, &stand);
    let path_step = outcome(&results, Step::Path);
    assert!(
        matches!(path_step, Outcome::Pending(_)) && !path_step.fails(),
        "{shell:?}: {path_step:?}"
    );
    let said = stand.said().join("\n");
    assert!(
        said.contains("reads no startup file that setup writes"),
        "{shell:?}: {said}"
    );
    assert!(
        fs::read_dir(world.home()).expect("home").next().is_none(),
        "{shell:?}: no file is written"
    );
    let Outcome::Pending(words) = path_step else {
        panic!("{path_step:?}");
    };
    (words.to_string(), host.kr_directory)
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
    let result = path::add(&profile, &world.home(), Path::new("/opt/kr/bin"));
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
    let again = path::add(&profile, &world.home(), Path::new("/opt/kr/bin"));
    assert_eq!(again.ok(), Some(Added::Written));
}

#[test]
fn a_file_that_is_not_a_small_regular_file_is_refused() {
    let world = World::new();
    let host = world.with_everything();
    fs::create_dir(world.zshrc()).expect("a folder");
    let results = run_yes(&host, &Stand::new(Answers::Defaults));
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    fs::remove_dir(world.zshrc()).expect("the case's own folder");
    let big = vec![b'#'; usize::try_from(path::READ_LIMIT).expect("a size") + 1];
    fs::write(world.zshrc(), &big).expect("a big profile");
    let results = run_yes(&host, &Stand::new(Answers::Defaults));
    assert!(matches!(outcome(&results, Step::Path), Outcome::Failed(_)));
    assert_eq!(
        fs::read(world.zshrc()).expect("the profile"),
        big,
        "left as it was"
    );
}

#[test]
fn a_lone_begin_mark_gets_no_second_block() {
    let world = World::new();
    let lone = format!("{ORIGINAL}{}\nexport KEEP=1\n", path::BEGIN);
    fs::write(world.zshrc(), &lone).expect("a profile");
    let results = run_yes(&world.with_everything(), &Stand::new(Answers::Defaults));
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
        let stand = Stand::new(Answers::Always(true));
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
    let added = path::add(&profile, &world.home(), directory).expect("written");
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
    assert!(path::add(&profile, &world.home(), directory).is_err());
    assert_eq!(fs::read(world.zshrc()).expect("the profile"), before);
}

#[test]
fn a_record_that_equals_the_one_read_is_not_written_again() {
    let world = World::new();
    let host = world.with_everything();
    let mut record = Record::default();
    let first = execute(&host, &yes(), &Stand::new(Answers::Defaults), &mut record);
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

#[test]
fn a_run_with_every_step_declined_writes_nothing() {
    let world = World::new();
    fs::remove_dir(world.state()).expect("the case's own empty folder");
    let mut host = world.with_everything();
    host.environment = Environment::Absent;
    let stand = Stand::new(Answers::Always(false));
    let mut record = Record::default();
    let results = execute(&host, &skipping(&["pair"]), &stand, &mut record);
    assert!(matches!(outcome(&results, Step::Path), Outcome::Declined));
    assert!(matches!(outcome(&results, Step::Shell), Outcome::Declined));
    assert!(matches!(outcome(&results, Step::Agents), Outcome::Declined));
    assert!(stand.actions().is_empty(), "{:?}", stand.actions());
    let kept = record
        .keep(&Loaded::Absent, &world.state(), acted(&results))
        .expect("kept");
    assert!(matches!(kept, Wrote::Unchanged));
    assert!(!world.state().exists(), "no state folder is made");
    assert!(!world.zshrc().exists(), "no profile is made");
}

#[test]
fn a_run_with_no_yes_keeps_no_record_even_where_the_search_path_has_kr() {
    let world = World::new();
    fs::remove_dir(world.state()).expect("the case's own empty folder");
    let mut host = world.with_everything();
    // This terminal's search path already finds a `kr` in the folder setup would write.
    fs::create_dir_all(&host.kr_directory).expect("the folder of kr");
    let program = host.kr_directory.join("kr");
    fs::write(&program, "#!/bin/sh\n").expect("a program");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("a mode");
    host.search_path.push(host.kr_directory.clone());
    let stand = Stand::new(Answers::Always(false));
    let mut record = Record::default();
    let results = execute(&host, &skipping(&["pair"]), &stand, &mut record);
    assert!(
        !acted(&results),
        "nothing ran: {:?}",
        results
            .iter()
            .map(|(step, one)| (step.id(), one.word()))
            .collect::<Vec<_>>()
    );
    let kept = record
        .keep(&Loaded::Absent, &world.state(), acted(&results))
        .expect("kept");
    assert!(matches!(kept, Wrote::Unchanged));
    assert!(!world.state().exists(), "no state folder is made");
}

#[test]
fn a_run_where_every_step_is_already_done_keeps_no_record() {
    let world = World::new();
    fs::remove_dir(world.state()).expect("the case's own empty folder");
    let host = world.with_everything();
    let profile = zshrc_profile(&world);
    let added = path::add(&profile, &world.home(), &host.kr_directory).expect("the block");
    assert_eq!(added, Added::Written);
    let stand =
        Stand::new(Answers::Always(false)).already(&["shell", "startup", "claude-code", "codex"]);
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
    let stand = Stand::new(Answers::Defaults);
    let _completion = run_steps(&host, &yes(), &stand, false);
    assert_eq!(
        found(&world).path_files,
        vec![world.zshrc()],
        "the record names the file that holds the block"
    );
}

/// ... and a run in which no step ran writes none, though the record differs from the one read.
#[test]
fn a_run_in_which_no_step_ran_writes_no_record() {
    let world = World::new();
    fs::remove_dir(world.state()).expect("the case's own empty folder");
    let mut host = world.with_everything();
    // This terminal's search path already finds a `kr` in the folder setup would write.
    fs::create_dir_all(&host.kr_directory).expect("the folder of kr");
    let program = host.kr_directory.join("kr");
    fs::write(&program, "#!/bin/sh\n").expect("a program");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("a mode");
    host.search_path.push(host.kr_directory.clone());
    let stand = Stand::new(Answers::Always(false));
    let _completion = run_steps(&host, &skipping(&["pair"]), &stand, false);
    assert!(stand.actions().is_empty(), "{:?}", stand.actions());
    assert!(!world.state().exists(), "no state folder is made");
}

#[test]
fn no_status_command_that_makes_the_identity_runs_before_a_yes() {
    let world = World::new();
    let mut host = world.with_everything();
    host.environment = Environment::Absent;
    // Every status command of the steps, the terminal's among them.
    let stand = Stand::new(Answers::Always(false)).with_terminal("terminal");
    let results = execute(&host, &skipping(&["pair"]), &stand, &mut Record::default());
    let asked_for_state = stand.calls().iter().any(|call| {
        matches!(
            call,
            Call::StartupShow | Call::SkillStatus(_) | Call::ProfileStatus | Call::AccountShow
        )
    });
    assert!(
        !asked_for_state,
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
    // Under `--yes` the terminal step is declined, with words, and reads nothing.
    let stand = Stand::new(Answers::Always(true)).with_terminal("terminal");
    let results = run_yes(&host, &stand);
    assert!(matches!(
        outcome(&results, Step::Terminal),
        Outcome::Declined
    ));
    assert!(
        !stand.calls().contains(&Call::ProfileStatus),
        "{:?}",
        stand.calls()
    );
    // A run that asks reads the terminal programs only after the yes.
    let stand = Stand::new(Answers::Always(true)).with_terminal("terminal");
    let results = execute(&host, &skipping(&["pair"]), &stand, &mut Record::default());
    assert!(matches!(outcome(&results, Step::Terminal), Outcome::Done));
    let events = stand.events.borrow();
    let asked = events
        .iter()
        .position(|event| matches!(event, Event::Asked(question, _) if question.contains("terminal programs")))
        .expect("the terminal question");
    let read = events
        .iter()
        .position(|event| *event == Event::Ran(Call::ProfileStatus))
        .expect("the terminal status read");
    assert!(asked < read, "the question comes before the read");
    drop(events);
    // Where the identity cannot be read, the steps that need it do nothing and say what to run.
    host.environment = Environment::Unreadable(Shown::said("the identity file is not readable"));
    let stand = Stand::new(Answers::Always(true)).with_terminal("terminal");
    let results = run_yes(&host, &stand);
    for step in [Step::Startup, Step::Agents, Step::Terminal] {
        assert!(
            matches!(outcome(&results, step), Outcome::Pending(_)),
            "{}",
            step.id()
        );
    }
    assert!(
        !stand.calls().contains(&Call::ProfileStatus),
        "{:?}",
        stand.calls()
    );
    assert!(
        !stand.actions().iter().any(|call| matches!(
            call,
            Call::StartupStandalone | Call::SkillInstall(_) | Call::ProfileInstall(_)
        )),
        "{:?}",
        stand.actions()
    );
}

#[test]
fn a_status_that_cannot_be_read_changes_nothing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Always(true))
        .with_terminal("terminal")
        .unreadable("kr shell install")
        .unreadable("kr host startup --set standalone")
        .unreadable("kr host terminal-profile status");
    let results = run_yes(&host, &stand);
    for step in [Step::Shell, Step::Startup, Step::Terminal] {
        let found = outcome(&results, step);
        assert!(
            matches!(found, Outcome::Pending(_)),
            "{}: {found:?}",
            step.id()
        );
    }
    assert!(
        !stand.actions().iter().any(|call| matches!(
            call,
            Call::ShellInstall | Call::StartupStandalone | Call::ProfileInstall(_)
        )),
        "{:?}",
        stand.actions()
    );
}

/// An answer that lacks what the step needs, or that says nothing at all, is no "nothing chosen":
/// the step is pending with words and changes nothing, also under `--yes`.
#[test]
fn a_status_answer_that_lacks_a_needed_field_is_pending_not_nothing_chosen() {
    let shell = "kr shell install";
    let startup = "kr host startup --set standalone";
    let agent = "kr skill install --agent claude-code --scope user";
    let terminal = "kr host terminal-profile status";
    let cases: [(&str, Step, &[&'static str]); 4] = [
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
            ],
        ),
        (
            terminal,
            Step::Terminal,
            &[
                "{}",
                r#"{"terminals":[{}]}"#,
                r#"{"terminals":[{"terminal":"terminal","installed":true}]}"#,
            ],
        ),
    ];
    for (retry, step, documents) in cases {
        for document in documents {
            let world = World::new();
            let host = world.with_everything();
            let stand = Stand::new(Answers::Always(true))
                .with_terminal("terminal")
                .replying(retry, document);
            let results = run_yes(&host, &stand);
            let found = outcome(&results, step);
            assert!(
                matches!(found, Outcome::Pending(_)),
                "{} with {document}: {found:?}",
                step.id()
            );
            let changed = stand.actions().iter().any(|call| match step {
                Step::Shell => matches!(call, Call::ShellInstall),
                Step::Startup => matches!(call, Call::StartupStandalone),
                Step::Agents => matches!(call, Call::SkillInstall(Agent::ClaudeCode)),
                _ => matches!(call, Call::ProfileInstall(_)),
            });
            assert!(!changed, "{} with {document}", step.id());
        }
    }
}

#[test]
fn the_end_of_input_at_the_pause_starts_no_pairing() {
    let world = World::new();
    let stand = Stand::new(Answers::Defaults).at_the_end_of_input();
    let results = execute(
        &world.with_everything(),
        &asking(),
        &stand,
        &mut Record::default(),
    );
    assert_eq!(stand.pauses(), 1, "setup waits for Enter once");
    assert!(
        !stand.attached().contains(&Call::Pair),
        "no pairing starts without an Enter: {:?}",
        stand.attached()
    );
    let pair = outcome(&results, Step::Pair);
    assert!(
        matches!(pair, Outcome::Pending(_)) && !pair.fails(),
        "{pair:?}"
    );
}

#[test]
fn a_second_run_with_the_real_shape_of_the_shell_status_asks_nothing() {
    let world = World::new();
    let host = world.with_everything();
    // The entry is installed already, and the stand-in's status says so in the shape of the real
    // document: in `entries`, each with `installed`. The second run's claim is the whole case.
    let stand = Stand::new(Answers::Defaults).already(&["shell"]);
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
    let asked_for_the_entry = stand.events.borrow().iter().any(
        |event| matches!(event, Event::Asked(question, _) if question.contains("shell entry")),
    );
    assert!(!asked_for_the_entry, "a second run asks nothing about it");
}

#[test]
fn a_kr_that_the_path_finds_elsewhere_does_not_count_as_this_one() {
    let world = World::new();
    world.program("kr");
    let host = world.with_everything();
    let stand = Stand::new(Answers::Defaults);
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert!(matches!(outcome(&results, Step::Path), Outcome::Done));
    let events = stand.events.borrow();
    let asked = events
        .iter()
        .find_map(|event| match event {
            Event::Asked(question, _) if question.contains("search path") => Some(question.clone()),
            _ => None,
        })
        .expect("the question of the step");
    assert!(asked.contains("this terminal finds a kr in"), "{asked}");
    assert!(asked.contains("not this one"), "{asked}");
}

#[test]
fn a_terminal_that_finds_no_kr_says_so_in_the_question() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Defaults);
    execute(&host, &asking(), &stand, &mut Record::default());
    let events = stand.events.borrow();
    let asked = events
        .iter()
        .find_map(|event| match event {
            Event::Asked(question, _) if question.contains("search path") => Some(question.clone()),
            _ => None,
        })
        .expect("the question of the step");
    assert!(
        asked.contains("this terminal does not find this kr yet"),
        "{asked}"
    );
}
