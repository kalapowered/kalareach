//! `kr setup`: what each step does, and what it never does.
//!
//! Every case works in a temporary home folder of its own and runs the steps against a stand-in for
//! the terminal and for this program's own commands. The stand-in records each line said, each
//! question asked and each command called, and starts nothing; no case writes a file outside its
//! own folder.

#![cfg(unix)]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use kr_cli::setup::path::{self, Added, Profile, Syntax};
use kr_cli::setup::plan::{Outcome, Plan, Record, Step};
use kr_cli::setup::steps::{Agent, Call, Host, Ran, Surface, TerminalId, execute};
use kr_client::shown::Shown;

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
}

/// The terminal and this program's own commands, recorded. The stand-in keeps a small world of
/// what the commands have done, so that a status command answers what an earlier install did.
struct Stand {
    events: RefCell<Vec<Event>>,
    world: RefCell<BTreeSet<String>>,
    failing: BTreeSet<&'static str>,
    terminals: Vec<&'static str>,
    answers: Answers,
}

impl Stand {
    fn new(answers: Answers) -> Self {
        Self {
            events: RefCell::new(Vec::new()),
            world: RefCell::new(BTreeSet::new()),
            failing: BTreeSet::new(),
            terminals: Vec::new(),
            answers,
        }
    }

    fn failing(mut self, retry: &'static str) -> Self {
        self.failing.insert(retry);
        self
    }

    fn with_terminal(mut self, terminal: &'static str) -> Self {
        self.terminals.push(terminal);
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
        match self.answers {
            Answers::Defaults => default_yes,
            Answers::Always(answer) => answer,
        }
    }

    fn invoke(&self, call: &Call) -> Ran {
        self.events.borrow_mut().push(Event::Ran(call.clone()));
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
            Call::ShellStatus => self.answer(format!(
                r#"{{"ok":true,"shells":[{{"shell":"zsh","flags":[{{"installed":{}}}]}}]}}"#,
                done("shell")
            )),
            Call::ShellInstall => make("shell".to_owned()),
            Call::StartupShow => self.answer(if done("startup") {
                r#"{"ok":true,"startup":{"controller":"standalone"}}"#.to_owned()
            } else {
                r#"{"ok":true,"startup":{"controller":null}}"#.to_owned()
            }),
            Call::StartupStandalone => make("startup".to_owned()),
            Call::NetworkJoin => make("network".to_owned()),
            Call::SkillStatus(agent) => self.answer(format!(
                r#"{{"ok":true,"status":{{"installed":{}}}}}"#,
                done(agent.id())
            )),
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
        }
    }

    fn pause(&self, prompt: &Shown) {
        self.events
            .borrow_mut()
            .push(Event::Paused(prompt.to_string()));
    }

    fn attach(&self, call: &Call) -> bool {
        self.events.borrow_mut().push(Event::Attached(call.clone()));
        !self.failing.contains(call.retry())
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
            search_path: vec![self.dir.path().join("bin")],
            kr_directory: self.dir.path().join("store").join("current").join("bin"),
            state_root: self.state(),
            root: false,
            macos: false,
            supported: true,
            in_session: false,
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
    assert_eq!(record.path_file, Some(world.zshrc()));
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
    let profile = path::profile(&world.home(), Some("zsh"), false);
    let added = path::add(&profile, &world.home(), Path::new("/opt/kr/bin")).expect("added");
    assert_eq!(added, Added::Written);
    let text = fs::read_to_string(&target).expect("the file");
    assert!(text.starts_with(ORIGINAL) && path::holds(&text), "{text}");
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
    let block = path::block(Syntax::Posix, Path::new("/opt/kr/bin")).expect("a block");
    for text in ["", ORIGINAL, "one\n\ntwo\n"] {
        let with = format!("{text}{}", path::addition(text, &block));
        assert!(path::holds(&with), "{with}");
        assert_eq!(path::without_block(&with), text);
    }
    assert_eq!(path::without_block(ORIGINAL), ORIGINAL);
    let fish = path::block(Syntax::Fish, Path::new("/opt/kr/bin")).expect("a block");
    assert!(fish.contains("fish_add_path \"/opt/kr/bin\""), "{fish}");
}

#[test]
fn a_directory_a_line_cannot_hold_writes_nothing() {
    for bad in [
        "/opt/k\"r",
        "/opt/$HOME",
        "/opt/`x`",
        "/opt/a\\b",
        "/opt/a\nb",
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
fn a_kr_already_on_the_search_path_changes_no_file() {
    let world = World::new();
    world.program("kr");
    let host = world.with_everything();
    let results = execute(
        &host,
        &yes(),
        &Stand::new(Answers::Defaults),
        &mut Record::default(),
    );
    assert!(matches!(
        outcome(&results, Step::Path),
        Outcome::AlreadyDone
    ));
    assert!(!world.zshrc().exists(), "no profile is made");
}

#[test]
fn the_profile_is_the_shells_own() {
    let home = Path::new("/home/someone");
    let file = |shell: Option<&str>, macos: bool| path::profile(home, shell, macos).file;
    assert_eq!(file(Some("zsh"), true), home.join(".zshrc"));
    assert_eq!(file(Some("bash"), true), home.join(".bash_profile"));
    assert_eq!(file(Some("bash"), false), home.join(".bashrc"));
    assert_eq!(
        file(Some("fish"), false),
        home.join(".config/fish/config.fish")
    );
    assert_eq!(file(Some("nu"), false), home.join(".profile"));
    assert_eq!(file(None, false), home.join(".profile"));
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
        (Call::ProfileStatus, "host terminal-profile status --json"),
        (
            Call::ProfileInstall(terminal),
            "host terminal-profile install iterm2",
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
            "skill status --agent claude-code --scope user --json",
            "skill install --agent claude-code --scope user",
            "skill status --agent codex --scope user --json",
            "skill install --agent codex --scope user",
            "host terminal-profile status --json",
            "host terminal-profile install iterm2",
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
            Call::StartupShow | Call::StartupStandalone => step == Step::Startup,
            Call::NetworkJoin => step == Step::Network,
            Call::SkillStatus(_) | Call::SkillInstall(_) => step == Step::Agents,
            Call::ProfileStatus | Call::ProfileInstall(_) => step == Step::Terminal,
            Call::Pair => step == Step::Pair,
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
    let mut record = Record::read(&world.state());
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
                Call::StartupShow | Call::StartupStandalone => step == Step::Startup,
                Call::NetworkJoin => step == Step::Network,
                Call::SkillStatus(_) | Call::SkillInstall(_) => step == Step::Agents,
                Call::ProfileStatus | Call::ProfileInstall(_) => step == Step::Terminal,
                Call::Pair => step == Step::Pair,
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
fn the_steps_of_the_next_part_say_so_and_run_nothing() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Defaults);
    let results = execute(&host, &yes(), &stand, &mut Record::default());
    for step in [Step::Login, Step::Start] {
        assert!(matches!(outcome(&results, step), Outcome::Later));
    }
    assert!(
        stand
            .said()
            .iter()
            .any(|line| line.contains("comes with the next part"))
    );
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
    assert_eq!(Record::read(&world.state()), Record::default());
    let mut record = Record::default();
    record.note(Step::Shell, &Outcome::Done);
    record.note(Step::Network, &Outcome::Declined);
    record.path_file = Some(world.zshrc());
    record.write(&world.state()).expect("written");
    let read = Record::read(&world.state());
    assert_eq!(read, record);
    assert!(read.holds(Step::Shell));
    assert!(!read.holds(Step::Network));
    assert!(
        !world.state().join("setup.json.partial").exists(),
        "no partial file stays"
    );
}

#[test]
fn the_pairing_runs_attached_and_setup_reads_how_it_ended() {
    let world = World::new();
    let host = world.with_everything();
    let stand = Stand::new(Answers::Always(true));
    let results = execute(&host, &asking(), &stand, &mut Record::default());
    assert_eq!(stand.attached(), [Call::Pair], "the pairing is attached");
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
        .position(|event| matches!(event, Event::Attached(_)))
        .expect("an attach");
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
    for plan in [yes(), skipping(&all)] {
        let stand = Stand::new(Answers::Defaults);
        execute(
            &world.with_everything(),
            &plan,
            &stand,
            &mut Record::default(),
        );
        let events = stand.events.borrow();
        let words = |needle: &str| {
            events
                .iter()
                .position(|event| matches!(event, Event::Said(line) if line.contains(needle)))
                .unwrap_or_else(|| panic!("{needle} is never said"))
        };
        let address = words("the address the read comes from and the time of the request");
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
    let mut host = world.with_everything();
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

#[test]
fn the_writer_adds_the_block_once() {
    let world = World::new();
    fs::write(world.zshrc(), ORIGINAL).expect("a profile");
    let profile = path::profile(&world.home(), Some("zsh"), false);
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
