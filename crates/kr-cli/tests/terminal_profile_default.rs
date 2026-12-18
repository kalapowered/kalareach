//! The terminal profile as an emulator's default: the gates, what each key held, the look, the
//! removal that puts the earlier default back first, and a change that waited for the program.
//!
//! Konsole's default is a line of a file, so its cases run on any machine. GNOME Terminal and
//! Ptyxis run the real `gsettings` against the schemas installed on the machine, with a keyfile of
//! the test's own as the backend, and skip loudly where the schema is not there unless
//! `KR_REQUIRE_LINUX_TERMINALS` is set, which makes it a failure: a machine that must run them sets it. Nothing
//! here reaches the person's own settings, and no terminal program runs: a program that is not
//! running is one that no change waits for, and a case that needs one running starts a copy of
//! `sleep` under the program's name, in a folder of its own, and holds the machine's table of
//! processes alone while it runs.
//!
//! On Linux the cases of `printed` run the real `kr host terminal-profile status` over a profile
//! whose change waits for its program and read the lines it prints, where no host runs and where a
//! host runs, on roots set by variables and on the account's own, which the command finds below the
//! case's home. A host there is a copy of `sleep` called `kr-controller` that the environment's lock
//! file names, which is what `kr` reads to tell that one runs.

#![cfg(unix)]

use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

#[path = "support/program_table.rs"]
mod program_table;
mod support;

use kr_shell_integration::host::terminal_profile::defaults::{
    Defaulting, KeyEnd, NoDefault, Outside, ShellEntry, Start, Trial, make_default,
    restore_defaults, undo_commands,
};
use kr_shell_integration::host::terminal_profile::record::{
    EarlierDefault, HeldProfiles, PROFILE_WRITTEN, Pending, ProfileRecord, RecordedProfile,
};
use kr_shell_integration::host::terminal_profile::{
    self as profile, Applied, ProfileHome, ProfileTerminal, Removed,
};

/// Every gate that needs nothing of a program holds.
const fn gates_hold() -> Outside {
    Outside {
        starts_at_sign_in: true,
        shell_entry: ShellEntry::InPlace,
        roots_from_environment: false,
        trial: Trial::Qualified,
    }
}

/// A person with a home of their own and the programs folder a terminal program is found in.
///
/// Every person looks at the machine's table of processes for as long as the case lives; a person
/// made for a case that starts a program holds it alone.
struct Person {
    // A program that a case starts is ended before its person is dropped, so the table is let go of
    // only when the program is gone from it.
    table: program_table::Hold<'static>,
    home: PathBuf,
    programs: PathBuf,
    /// The roots the person's record and host are in. They are the tree's own, which a command is
    /// given by variables, until [`Person::on_own_roots`] moves them to the ones a command finds.
    roots: kr_ipc::paths::HostPaths,
    // Declared last: the directory is removed after every field above has let go of its files.
    tree: kr_ipc::testing::TempHost,
}

impl Person {
    fn new(program: &str) -> Self {
        Self::holding(program, program_table::MACHINE.look())
    }

    /// A person for a case that starts a program under a terminal program's name: the case runs with
    /// no other case looking at the table of processes.
    fn alone(program: &str) -> Self {
        Self::holding(program, program_table::MACHINE.alone())
    }

    fn holding(program: &str, table: program_table::Hold<'static>) -> Self {
        let tree = kr_ipc::testing::TempHost::create();
        let home = tree.root().join("home");
        let programs = tree.root().join("programs");
        for directory in [&home, &programs, &home.join(".config")] {
            std::fs::create_dir_all(directory).expect("a directory");
        }
        std::fs::write(programs.join(program), b"#!/bin/sh\n").expect("a program");
        Self {
            table,
            home,
            programs,
            roots: tree.paths().clone(),
            tree,
        }
    }

    /// The person's roots become the ones a command finds below the home when no root variable is
    /// set, which are the account's own on Linux: a record, and a host that runs, are then the ones
    /// such a command reads. The tree's own roots are left where they are.
    #[cfg(target_os = "linux")]
    fn on_own_roots(mut self) -> Self {
        let roots = kr_ipc::paths::HostPaths::new(
            self.home.join(".cache/kalareach/run"),
            self.home.join(".local/state/kalareach"),
        )
        .expect("absolute roots");
        let id = roots
            .open_environment_id()
            .expect("an environment identity");
        roots
            .environment(id)
            .create()
            .expect("environment directories");
        self.roots = roots;
        self
    }

    fn places(&self) -> ProfileHome {
        ProfileHome::under(&self.home, vec![self.programs.clone()])
    }

    fn command(&self) -> Vec<String> {
        [
            self.tree
                .root()
                .join("kr dir")
                .join("kr")
                .to_str()
                .expect("text"),
            "new",
            "--attach",
            "--or-shell",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// Runs `work` with the record held, as a command does.
    fn held<T>(&self, work: impl FnOnce(&HeldProfiles<'_>) -> T) -> T {
        let writers = kr_cli::barrier::hold(&self.roots).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &PROFILE_WRITTEN).expect("a permit");
        let record = ProfileRecord::in_state_directory(self.roots.state_root());
        let held = record.hold(&permit).expect("holds the record");
        work(&held)
    }

    fn install(&self, terminal: ProfileTerminal) {
        let places = self.places();
        self.held(|held| {
            let recorded = held.profile(terminal).expect("reads");
            let plan = profile::plan(terminal, &places, &self.command(), recorded.as_ref())
                .expect("plans");
            profile::install(held, &plan).expect("installs");
        });
    }

    fn make(&self, terminal: ProfileTerminal, outside: &Outside) -> Defaulting {
        let places = self.places();
        self.held(|held| make_default(held, terminal, &places, outside).expect("no failure"))
    }

    fn remove(&self, terminal: ProfileTerminal) -> Removed {
        let places = self.places();
        self.held(|held| profile::remove(held, terminal, &places).expect("removes"))
    }

    fn recorded(&self, terminal: ProfileTerminal) -> Option<RecordedProfile> {
        ProfileRecord::in_state_directory(self.roots.state_root())
            .profiles()
            .expect("the record reads")
            .into_iter()
            .find(|profile| profile.terminal == terminal)
    }
}

// Konsole.

const KONSOLE: ProfileTerminal = ProfileTerminal::Konsole;
const RC: &str = "[Desktop Entry]\nDefaultProfile=Mine.profile\n\n[Other]\nKey=Value\n";

/// Konsole as a person who has used it has it: a default profile of their own in `konsolerc`.
fn konsole_person(rc: Option<&str>) -> Person {
    konsole_person_of(Person::new("konsole"), rc)
}

/// [`konsole_person`] for a case that starts a program under Konsole's name.
fn konsole_person_alone(rc: Option<&str>) -> Person {
    konsole_person_of(Person::alone("konsole"), rc)
}

fn konsole_person_of(person: Person, rc: Option<&str>) -> Person {
    let profiles = person.home.join(".local/share/konsole");
    std::fs::create_dir_all(&profiles).expect("a directory");
    for name in ["Mine.profile", "Third.profile"] {
        std::fs::write(
            profiles.join(name),
            "[General]\nName=Theirs\nParent=FALLBACK/\n",
        )
        .expect("a profile");
    }
    if let Some(rc) = rc {
        std::fs::write(person.home.join(".config/konsolerc"), rc).expect("konsolerc");
    }
    person
}

fn konsolerc(person: &Person) -> String {
    std::fs::read_to_string(person.home.join(".config/konsolerc")).unwrap_or_default()
}

fn konsole_profile(person: &Person) -> String {
    std::fs::read_to_string(person.home.join(".local/share/konsole/KalaReach.profile"))
        .unwrap_or_default()
}

/// KR-REQ-01.21: the default is made where the gates hold, with what the key held recorded and the
/// look of the earlier default; a removal puts the key back as it was, and the profile is gone.
#[test]
fn a_default_made_by_an_install_is_put_back_first_by_a_removal() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    assert_eq!(
        konsolerc(&person),
        RC,
        "an install alone leaves the default"
    );

    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    assert!(konsolerc(&person).contains("DefaultProfile=KalaReach.profile"));
    assert!(
        konsolerc(&person).contains("[Other]\nKey=Value\n"),
        "the rest of the file is as it was: {}",
        konsolerc(&person)
    );
    assert!(
        konsole_profile(&person).contains("Parent=Mine.profile\n"),
        "the profile looks as the earlier default does: {}",
        konsole_profile(&person)
    );
    let recorded = person.recorded(KONSOLE).expect("recorded");
    assert_eq!(recorded.defaults.len(), 1);
    assert_eq!(
        recorded.defaults[0].was,
        EarlierDefault::Value("Mine.profile".to_owned())
    );
    assert_eq!(recorded.defaults[0].wrote, "KalaReach.profile");
    assert!(recorded.made_the_default());

    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    assert_eq!(konsolerc(&person), RC, "the default is back as it was");
    assert_eq!(konsole_profile(&person), "", "the profile is gone");
    assert!(person.recorded(KONSOLE).is_none());
}

/// The record gives, for a profile that is the default, the line that puts the earlier default back
/// with no `kr`; for a profile that never was, nothing.
#[test]
fn the_record_gives_the_line_that_puts_the_earlier_default_back_without_kr() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    assert!(
        undo_commands(&person.recorded(KONSOLE).expect("recorded")).is_empty(),
        "no default was made, so nothing is to be put back"
    );
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    let lines = undo_commands(&person.recorded(KONSOLE).expect("recorded"));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("[Desktop Entry] section of")
            && lines[0].ends_with("set the line DefaultProfile=Mine.profile"),
        "{lines:?}"
    );
}

/// A second make while the key still names the profile keeps the first earlier default and copies
/// the look no second time.
#[test]
fn a_second_make_keeps_the_first_earlier_default() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    let profile_after_first = konsole_profile(&person);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Already);
    assert_eq!(konsole_profile(&person), profile_after_first);
    let recorded = person.recorded(KONSOLE).expect("recorded");
    assert_eq!(
        recorded.defaults[0].was,
        EarlierDefault::Value("Mine.profile".to_owned()),
        "the earlier default is not the profile itself"
    );
    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    assert_eq!(konsolerc(&person), RC);
}

/// An install again, after the default was made, keeps the look the default gave the profile: the
/// parent it names stays, the default stays, and the removal still puts the earlier default back.
#[test]
fn a_file_profile_installed_again_after_the_default_keeps_its_parent() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    assert!(konsole_profile(&person).contains("Parent=Mine.profile\n"));

    person.install(KONSOLE);
    let again = konsole_profile(&person);
    assert!(
        again.contains("Parent=Mine.profile\n"),
        "the look stays through an install again: {again}"
    );
    assert!(konsolerc(&person).contains("DefaultProfile=KalaReach.profile"));
    assert!(
        person
            .recorded(KONSOLE)
            .expect("recorded")
            .made_the_default()
    );
    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    assert_eq!(konsolerc(&person), RC);
}

/// `konsolerc` is the person's own file and is replaced as a startup file is: a link to it stays a
/// link and the file behind it is written, the file keeps its mode, and no other file is left beside
/// it. A make through the link records the key and the restore puts it back the same way.
#[test]
fn konsolerc_is_written_through_a_link_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let person = konsole_person(None);
    let behind = person.home.join("dotfiles");
    std::fs::create_dir_all(&behind).expect("a directory");
    let target = behind.join("konsolerc");
    std::fs::write(&target, RC).expect("konsolerc");
    // Not the mode of a file the writer makes new (owner-only): a mode that is not copied is seen.
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).expect("a mode");
    let link = person.home.join(".config/konsolerc");
    std::os::unix::fs::symlink(&target, &link).expect("a link");

    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    assert!(
        std::fs::symlink_metadata(&link)
            .expect("the link")
            .file_type()
            .is_symlink(),
        "the link is still a link"
    );
    let written = std::fs::read_to_string(&target).expect("the file behind the link");
    assert!(
        written.contains("DefaultProfile=KalaReach.profile"),
        "the file behind the link holds the default: {written}"
    );
    assert_eq!(
        std::fs::metadata(&target)
            .expect("the file")
            .permissions()
            .mode()
            & 0o777,
        0o640,
        "the file keeps its mode"
    );
    let beside: Vec<_> = std::fs::read_dir(&behind)
        .expect("the folder")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(beside, vec![std::ffi::OsString::from("konsolerc")]);

    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    assert_eq!(std::fs::read_to_string(&target).expect("restored"), RC);
    assert!(
        std::fs::symlink_metadata(&link)
            .expect("the link")
            .file_type()
            .is_symlink()
    );
}

/// KR-REQ-01.21: a `konsolerc` that is a link to nothing is not followed, as a link to a file is, for
/// there is no file behind it to write, and it is not an unset key either: the key cannot be read,
/// so no default is made, the link and the folder it points into are as they were, and the record
/// holds no default that no key holds.
#[test]
fn a_konsolerc_that_is_a_link_to_nothing_gets_no_default_and_is_left_as_it_is() {
    let person = konsole_person(None);
    let link = person.home.join(".config/konsolerc");
    let target = person.home.join("dotfiles/konsolerc");
    std::os::unix::fs::symlink(&target, &link).expect("a link");

    person.install(KONSOLE);
    assert_eq!(
        person.make(KONSOLE, &gates_hold()),
        Defaulting::Not(NoDefault::KeyUnreadable)
    );
    assert_eq!(
        std::fs::read_link(&link).expect("it is still a link"),
        target,
        "the link is as it was"
    );
    assert!(
        !person.home.join("dotfiles").exists(),
        "nothing was written behind the link"
    );
    let recorded = person.recorded(KONSOLE).expect("the profile is recorded");
    assert!(
        recorded.defaults.is_empty() && !recorded.made_the_default(),
        "the record holds no default that no key holds"
    );

    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    assert_eq!(
        std::fs::read_link(&link).expect("it is still a link"),
        target,
        "a removal leaves the link as it was"
    );
    assert!(!person.home.join("dotfiles").exists());
}

/// A default the person set since the install is the earlier default that a make records and a
/// removal puts back.
#[test]
fn a_default_changed_before_the_make_is_the_earlier_default_that_is_recorded() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    let changed = RC.replace("Mine.profile", "Third.profile");
    std::fs::write(person.home.join(".config/konsolerc"), &changed).expect("konsolerc");
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    assert_eq!(
        person.recorded(KONSOLE).expect("recorded").defaults[0].was,
        EarlierDefault::Value("Third.profile".to_owned())
    );
    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    assert_eq!(konsolerc(&person), changed);
}

/// A default the person moved after the make is theirs: the removal takes the profile out and
/// leaves their choice.
#[test]
fn a_default_the_person_moved_is_left_theirs() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    let moved = RC.replace("Mine.profile", "Third.profile");
    std::fs::write(person.home.join(".config/konsolerc"), &moved).expect("konsolerc");
    let places = person.places();
    let ends = person.held(|held| restore_defaults(held, KONSOLE, &places).expect("restores"));
    assert_eq!(ends, vec![KeyEnd::TheirsKept]);
    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    assert_eq!(konsolerc(&person), moved, "their choice stands");
}

/// An install again withdraws a removal that waited: the profile is wanted, so nothing waits for the
/// program, and the host does not take the profile out at the program's next exit.
#[test]
fn an_install_withdraws_a_removal_that_waited() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    person.held(|held| {
        let recorded = held.profile(KONSOLE).expect("reads").expect("recorded");
        held.put(RecordedProfile {
            pending: Some(Pending::Remove),
            ..recorded
        })
        .expect("records");
    });
    person.install(KONSOLE);
    assert_eq!(person.recorded(KONSOLE).expect("recorded").pending, None);
    let places = person.places();
    let applied = person.held(|held| profile::apply(held, KONSOLE, &places, &gates_hold()));
    assert_eq!(
        applied.expect("applies"),
        Applied::NothingPending,
        "nothing waits, so the host takes nothing out"
    );
    assert!(!konsole_profile(&person).is_empty(), "the profile stands");
}

/// A profile that the person made the default by hand stays when a removal that waited is made:
/// the removal is over, the profile stays recorded and nothing waits for the program any more, or
/// the host would try the same removal at each exit of the program with the same result.
#[test]
fn a_removal_that_waited_is_over_where_the_profile_is_still_the_default() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    let by_hand = RC.replace("Mine.profile", "KalaReach.profile");
    std::fs::write(person.home.join(".config/konsolerc"), &by_hand).expect("konsolerc");
    person.held(|held| {
        let recorded = held.profile(KONSOLE).expect("reads").expect("recorded");
        held.put(RecordedProfile {
            pending: Some(Pending::Remove),
            ..recorded
        })
        .expect("records");
    });
    let places = person.places();
    let applied = person.held(|held| profile::apply(held, KONSOLE, &places, &gates_hold()));
    assert_eq!(
        applied.expect("applies"),
        Applied::Removed(Removed::Default)
    );
    let recorded = person
        .recorded(KONSOLE)
        .expect("the profile stays recorded");
    assert_eq!(recorded.pending, None, "nothing waits for the program now");
    assert_eq!(konsolerc(&person), by_hand, "their default stands");
    // Their choice moved, the removal asked for again takes the profile out.
    std::fs::write(person.home.join(".config/konsolerc"), RC).expect("konsolerc");
    assert_eq!(person.remove(KONSOLE), Removed::Removed);
}

/// A key that was not set is deleted by the removal, and the rest of the file is kept.
#[test]
fn a_key_that_was_not_set_is_deleted_by_the_removal() {
    let person = konsole_person(Some("[General]\nX=1\n"));
    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    assert_eq!(
        person.recorded(KONSOLE).expect("recorded").defaults[0].was,
        EarlierDefault::Absent
    );
    assert!(konsolerc(&person).contains("DefaultProfile=KalaReach.profile"));
    assert_eq!(person.remove(KONSOLE), Removed::Removed);
    let after = konsolerc(&person);
    assert!(!after.contains("DefaultProfile"), "{after}");
    assert!(after.contains("[General]\nX=1\n"), "{after}");
}

/// Each gate that fails writes nothing: the file, the profile and the record are as they were.
#[test]
fn a_gate_that_fails_writes_nothing() {
    let cases = [
        (
            Outside {
                starts_at_sign_in: false,
                ..gates_hold()
            },
            NoDefault::SignInStart,
        ),
        (
            Outside {
                shell_entry: ShellEntry::NotInPlace,
                ..gates_hold()
            },
            NoDefault::ShellEntry,
        ),
        (
            Outside {
                roots_from_environment: true,
                ..gates_hold()
            },
            NoDefault::StateRoots,
        ),
        (
            Outside {
                trial: Trial::Failed,
                ..gates_hold()
            },
            NoDefault::TrialFailed,
        ),
    ];
    for (outside, gate) in cases {
        let person = konsole_person(Some(RC));
        person.install(KONSOLE);
        let profile_before = konsole_profile(&person);
        assert_eq!(person.make(KONSOLE, &outside), Defaulting::Not(gate));
        assert_eq!(konsolerc(&person), RC, "{gate:?}");
        assert_eq!(konsole_profile(&person), profile_before, "{gate:?}");
        assert!(
            !person
                .recorded(KONSOLE)
                .expect("recorded")
                .made_the_default()
        );
    }
}

/// An earlier default that starts a command of its own is no default, with its own word.
#[test]
fn an_earlier_default_that_starts_a_command_gives_no_default() {
    let person = konsole_person(Some(RC));
    std::fs::write(
        person.home.join(".local/share/konsole/Mine.profile"),
        "[General]\nName=Theirs\nCommand=/opt/tools/session\n",
    )
    .expect("a profile");
    person.install(KONSOLE);
    assert_eq!(
        person.make(KONSOLE, &gates_hold()),
        Defaulting::Not(NoDefault::EarlierDefaultStarts(Start::Command))
    );
    assert_eq!(konsolerc(&person), RC);
}

/// A key that cannot be read is written over by nothing.
#[test]
fn a_key_that_cannot_be_read_is_not_written_over() {
    let person = konsole_person(None);
    // A directory where the file should be: it does not read, and it is not "not there".
    std::fs::create_dir(person.home.join(".config/konsolerc")).expect("a directory");
    person.install(KONSOLE);
    assert_eq!(
        person.make(KONSOLE, &gates_hold()),
        Defaulting::Not(NoDefault::KeyUnreadable)
    );
    assert!(person.home.join(".config/konsolerc").is_dir());
    assert!(
        !person
            .recorded(KONSOLE)
            .expect("recorded")
            .made_the_default()
    );
}

/// A change that waited for the program is made from the record alone, with the gates read again;
/// nothing waits where nothing is pending.
#[test]
fn a_pending_install_is_applied_from_the_record_alone() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    let places = person.places();
    let outside = gates_hold();
    let nothing = person.held(|held| profile::apply(held, KONSOLE, &places, &outside));
    assert_eq!(nothing.expect("applies"), Applied::NothingPending);

    person.held(|held| {
        let waiting = held.profile(KONSOLE).expect("reads").expect("recorded");
        held.put(RecordedProfile {
            pending: Some(Pending::Install),
            ..waiting
        })
        .expect("records");
    });
    assert_eq!(konsolerc(&person), RC, "the pending change wrote nothing");
    let applied = person.held(|held| profile::apply(held, KONSOLE, &places, &outside));
    assert_eq!(
        applied.expect("applies"),
        Applied::Installed(Defaulting::Made)
    );
    assert!(konsolerc(&person).contains("DefaultProfile=KalaReach.profile"));
    assert_eq!(person.recorded(KONSOLE).expect("recorded").pending, None);
}

/// A change that waited ends once its default is made or is refused for a reason that lasts (the
/// host's start, the shell's entry), and stays pending where the next exit of the program may find
/// otherwise: a trial session that failed or was not made, and a key that cannot be read. A
/// pending change that was cleared before its default was made would be lost on such a failure.
#[test]
fn a_pending_install_stays_pending_until_its_default_is_made_or_refused_for_good() {
    let waiting = |person: &Person| {
        person.held(|held| {
            let recorded = held.profile(KONSOLE).expect("reads").expect("recorded");
            held.put(RecordedProfile {
                pending: Some(Pending::Install),
                ..recorded
            })
            .expect("records");
        });
    };
    for (outside, gate, over) in [
        (
            Outside {
                trial: Trial::Failed,
                ..gates_hold()
            },
            NoDefault::TrialFailed,
            false,
        ),
        (
            Outside {
                trial: Trial::NotRun,
                ..gates_hold()
            },
            NoDefault::TrialNotRun,
            false,
        ),
        (
            Outside {
                starts_at_sign_in: false,
                ..gates_hold()
            },
            NoDefault::SignInStart,
            true,
        ),
        (
            Outside {
                shell_entry: ShellEntry::NotInPlace,
                ..gates_hold()
            },
            NoDefault::ShellEntry,
            true,
        ),
    ] {
        let person = konsole_person(Some(RC));
        person.install(KONSOLE);
        waiting(&person);
        let places = person.places();
        let applied = person.held(|held| profile::apply(held, KONSOLE, &places, &outside));
        assert_eq!(
            applied.expect("applies"),
            Applied::Installed(Defaulting::Not(gate)),
            "{gate:?}"
        );
        assert_eq!(
            person.recorded(KONSOLE).expect("recorded").pending,
            (!over).then_some(Pending::Install),
            "{gate:?}: the change is over only where the reason lasts"
        );
    }

    // A key that cannot be read is a reason the next exit may not find again.
    let person = konsole_person(None);
    std::fs::create_dir(person.home.join(".config/konsolerc")).expect("a directory");
    person.install(KONSOLE);
    waiting(&person);
    let places = person.places();
    let applied = person.held(|held| profile::apply(held, KONSOLE, &places, &gates_hold()));
    assert_eq!(
        applied.expect("applies"),
        Applied::Installed(Defaulting::Not(NoDefault::KeyUnreadable))
    );
    assert_eq!(
        person.recorded(KONSOLE).expect("recorded").pending,
        Some(Pending::Install)
    );
}

/// A removal that waited is made from the record alone: the default goes back and the entry goes.
#[test]
fn a_pending_removal_puts_the_default_back_and_forgets_the_entry() {
    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    person.held(|held| {
        let made = held.profile(KONSOLE).expect("reads").expect("recorded");
        held.put(RecordedProfile {
            pending: Some(Pending::Remove),
            ..made
        })
        .expect("records");
    });
    let places = person.places();
    let outside = gates_hold();
    let applied = person.held(|held| profile::apply(held, KONSOLE, &places, &outside));
    assert_eq!(
        applied.expect("applies"),
        Applied::Removed(Removed::Removed)
    );
    assert_eq!(konsolerc(&person), RC);
    assert!(person.recorded(KONSOLE).is_none());
}

/// A program that runs under the name `konsole`, in a folder of the case's own: a copy of `sleep`,
/// so that no real terminal program starts. It is ended when it is dropped.
///
/// The process table is the machine's, and the library looks at it for every case: a case that
/// expects its change to be made would find one waiting while another case's copy runs. A case that
/// starts one therefore runs alone: its person holds the table alone (`support/program_table.rs`)
/// under `cargo test`, and `.config/nextest.toml` says the same for nextest (`threads-required`).
struct Running(Child);

impl Running {
    fn as_konsole(person: &Person) -> Self {
        assert!(
            person.table.is_alone(),
            "a program under a terminal program's name is started by a case that runs alone"
        );
        Self::named(person, "konsole")
    }

    /// A copy of `sleep` called `name`, in the case's own folder. Only a program that is called
    /// after a terminal program is the table's to hold alone: [`Self::as_konsole`] asks for that.
    ///
    /// The copy runs as `sleep`: where `sleep` is one multi-call program for many tools (uutils
    /// coreutils), a copy that ran under its new name would look that name up and end at once, and
    /// no process of that name would be left. The name the table of processes reads is the file's.
    fn named(person: &Person, name: &str) -> Self {
        let folder = person.tree.root().join("running");
        std::fs::create_dir_all(&folder).expect("a folder");
        let copy = folder.join(name);
        let sleep = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
            .expect("a sleep program");
        std::fs::copy(&sleep, &copy).expect("a copy of sleep");
        let child = Command::new(&copy)
            .arg0("sleep")
            .arg("600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("starts");
        Self(child)
    }

    /// The program quits, and is gone from the table of programs when this returns.
    fn quit(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.quit();
    }
}

/// A removal says what became of the key it put back, as the restore alone says it, and a profile
/// that was never the default has no key to say.
#[test]
fn a_removal_reports_the_end_of_each_key_it_put_back() {
    let alone = konsole_person(Some(RC));
    alone.install(KONSOLE);
    assert_eq!(alone.make(KONSOLE, &gates_hold()), Defaulting::Made);
    let places = alone.places();
    let restored = alone.held(|held| restore_defaults(held, KONSOLE, &places).expect("restores"));

    let person = konsole_person(Some(RC));
    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    let places = person.places();
    let removed =
        person.held(|held| profile::remove_reporting(held, KONSOLE, &places).expect("removes"));
    assert_eq!(removed, (Removed::Removed, vec![KeyEnd::Restored]));
    assert_eq!(removed.1, restored, "the ends are the restore's own");
    assert_eq!(konsolerc(&person), RC);

    let plain = konsole_person(Some(RC));
    plain.install(KONSOLE);
    let places = plain.places();
    let removed =
        plain.held(|held| profile::remove_reporting(held, KONSOLE, &places).expect("removes"));
    assert_eq!(removed, (Removed::Removed, Vec::new()));
    assert_eq!(konsolerc(&plain), RC, "no key was touched");
}

/// Where the program runs and holds the profile as its default, the removal waits: no key is
/// touched, the record holds the removal, and the change is made from the record once the program
/// has quit.
#[test]
fn a_removal_waits_for_a_running_program_that_holds_the_default() {
    let person = konsole_person_alone(Some(RC));
    person.install(KONSOLE);
    assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
    let mut running = Running::as_konsole(&person);
    let places = person.places();
    let waited =
        person.held(|held| profile::remove_reporting(held, KONSOLE, &places).expect("records"));
    assert_eq!(waited, (Removed::Waiting, Vec::new()));
    assert!(
        konsolerc(&person).contains("DefaultProfile=KalaReach.profile"),
        "the key was not touched: {}",
        konsolerc(&person)
    );
    assert!(
        !konsole_profile(&person).is_empty(),
        "the profile is still there"
    );
    assert_eq!(
        person.recorded(KONSOLE).expect("recorded").pending,
        Some(Pending::Remove)
    );

    let still = person.held(|held| profile::apply(held, KONSOLE, &places, &gates_hold()));
    assert_eq!(still.expect("applies"), Applied::Waiting);

    running.quit();
    let applied = person.held(|held| profile::apply(held, KONSOLE, &places, &gates_hold()));
    assert_eq!(
        applied.expect("applies"),
        Applied::Removed(Removed::Removed)
    );
    assert_eq!(konsolerc(&person), RC, "the default is back");
    assert_eq!(konsole_profile(&person), "");
    assert!(person.recorded(KONSOLE).is_none());
}

/// A profile that is a file and was never the default has nothing the program holds, so the
/// removal is made at once while the program runs.
#[test]
fn a_file_profile_that_is_no_default_is_removed_at_once_while_the_program_runs() {
    let person = konsole_person_alone(Some(RC));
    person.install(KONSOLE);
    let _running = Running::as_konsole(&person);
    let places = person.places();
    let removed =
        person.held(|held| profile::remove_reporting(held, KONSOLE, &places).expect("removes"));
    assert_eq!(removed, (Removed::Removed, Vec::new()));
    assert_eq!(konsole_profile(&person), "");
    assert!(person.recorded(KONSOLE).is_none());
}

/// A trial left for the change that makes the default writes no default: where the program does not
/// run the default is refused for want of a trial, and where it runs the change waits.
#[test]
fn a_default_is_never_written_on_a_trial_left_for_later() {
    let person = konsole_person_alone(Some(RC));
    person.install(KONSOLE);
    let later = Outside {
        trial: Trial::Later,
        ..gates_hold()
    };
    assert_eq!(
        person.make(KONSOLE, &later),
        Defaulting::Not(NoDefault::TrialNotRun)
    );
    assert_eq!(konsolerc(&person), RC, "no key was written");
    assert!(
        !person
            .recorded(KONSOLE)
            .expect("recorded")
            .made_the_default()
    );

    let _running = Running::as_konsole(&person);
    assert_eq!(person.make(KONSOLE, &later), Defaulting::Waits);
    assert_eq!(
        person.recorded(KONSOLE).expect("recorded").pending,
        Some(Pending::Install)
    );
    assert_eq!(
        konsolerc(&person),
        RC,
        "the change waits and writes nothing"
    );
}

/// What the real `kr host terminal-profile status` prints of a profile whose change waits for its
/// program. Konsole is listed on Linux alone, so these cases run there.
///
/// The command runs with the roots of the person's tree, which it is given by variables, or on the
/// roots it finds by itself. On Linux those derive from `HOME`, `XDG_RUNTIME_DIR` and
/// `XDG_STATE_HOME` alone, so a command run with an empty environment, `HOME` the case's home and no
/// root variable has the account's own roots below that home, and no case reaches the person's real
/// ones. The states of the host that the cases read are no host running and a host running on roots
/// of its own, each on roots set by variables, and no host running and a host that makes the change
/// on the account's own roots.
#[cfg(target_os = "linux")]
mod printed {
    use super::*;

    /// The sentence above the commands that put the earlier default back with no `kr`.
    const LEAD_IN: &str = "with no kr, from an SSH login or a text console, with the program quit first, this puts the earlier default back:";

    /// Records that the profile's install or removal waits for its program.
    fn waits_for_the_program(person: &Person, pending: Pending) {
        person.held(|held| {
            let recorded = held.profile(KONSOLE).expect("reads").expect("recorded");
            held.put(RecordedProfile {
                pending: Some(pending),
                ..recorded
            })
            .expect("records");
        });
    }

    /// Makes the lock file of the person's environment name `running`, as a daemon that holds the
    /// environment does: the process `kr` takes for the host of these roots.
    fn name_as_holder(person: &Person, running: &Running) {
        let id = person
            .roots
            .open_environment_id()
            .expect("an environment identity");
        std::fs::write(
            person.roots.environment(id).singleton_lock(),
            format!("{}\n", running.0.id()),
        )
        .expect("the lock file");
    }

    /// What the real `kr host terminal-profile status` prints for the person, with the person's
    /// programs alone on the search path. The person's roots are given to the command by variables,
    /// unless the person is on the roots a command finds by itself: then it gets none.
    fn status(person: &Person) -> String {
        let mut command = Command::new(support::kr());
        command
            .args(["host", "terminal-profile", "status"])
            .env_clear()
            .env("PATH", &person.programs)
            .env("HOME", &person.home)
            .env("SHELL", "/bin/sh");
        if person.roots == *person.tree.paths() {
            command
                .env("KR_RUNTIME_DIR", person.roots.runtime_root())
                .env("KR_STATE_DIR", person.roots.state_root());
        }
        let output = command
            .current_dir(&person.home)
            .stdin(Stdio::null())
            .output()
            .expect("kr runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{said}");
        said
    }

    /// The one line `status` prints about a change that waits.
    fn pending_line(said: &str) -> &str {
        let mut lines = said
            .lines()
            .filter(|line| line.trim_start().starts_with("pending:"));
        let line = lines
            .next()
            .unwrap_or_else(|| panic!("a line about a change that waits: {said}"));
        assert!(lines.next().is_none(), "one line about the change: {said}");
        line
    }

    /// Where the roots are set and no host runs, nothing makes a change that waits, and a host
    /// started with those roots would make none: the line says so, names `apply` and no restart, and
    /// says nothing of a host with roots of its own. A lock file that names a process which is not
    /// the control daemon is no host either.
    #[test]
    fn a_change_that_waits_says_no_host_runs_where_the_roots_are_set_and_none_has_started() {
        let person = konsole_person(Some(RC));
        person.install(KONSOLE);
        let not_a_daemon = Running::named(&person, "kr-not-the-daemon");
        for named in [false, true] {
            if named {
                name_as_holder(&person, &not_a_daemon);
            }
            for (pending, what) in [(Pending::Install, "install"), (Pending::Remove, "removal")] {
                waits_for_the_program(&person, pending);
                let said = status(&person);
                let line = pending_line(&said);
                assert!(
                    line.contains(&format!(
                        "Konsole ({what}) is not made, for no KalaReach host runs"
                    )),
                    "{named} {what}: {said}"
                );
                assert!(
                    line.contains("a host that runs with these roots makes no change"),
                    "{named} {what}: {said}"
                );
                assert!(
                    line.contains("kr host terminal-profile apply"),
                    "{named} {what}: {said}"
                );
                assert!(
                    !line.contains("kr host restart")
                        && !line.contains("roots of its own")
                        && !line.contains("applies when you quit"),
                    "{named} {what}: {said}"
                );
            }
        }
    }

    /// Where the roots are set and a host runs, the host's watch makes no change that waits: the
    /// line says that the host runs with roots of its own, names `apply`, and does not promise that
    /// the host makes the change or name a restart.
    #[test]
    fn a_change_that_waits_says_the_host_has_roots_of_its_own_where_a_host_runs_on_set_roots() {
        let person = konsole_person(Some(RC));
        person.install(KONSOLE);
        let daemon = Running::named(&person, "kr-controller");
        name_as_holder(&person, &daemon);
        for (pending, what) in [(Pending::Install, "install"), (Pending::Remove, "removal")] {
            waits_for_the_program(&person, pending);
            let said = status(&person);
            let line = pending_line(&said);
            assert!(
                line.contains(&format!(
                    "Konsole ({what}) is not made by the host, which runs with roots of its own"
                )),
                "{what}: {said}"
            );
            assert!(
                line.contains("kr host terminal-profile apply"),
                "{what}: {said}"
            );
            assert!(
                !line.contains("no KalaReach host runs")
                    && !line.contains("kr host restart")
                    && !line.contains("applies when you quit"),
                "{what}: {said}"
            );
        }
    }

    /// On the account's own roots, which `status` finds below the home with no variable set, a host
    /// that runs makes the change when the program quits: the line says so and says nothing of roots
    /// of its own. With no host the line names `kr host restart`, which makes the change there. A
    /// command that did not find these roots to be the account's own, as `are_the_defaults` does,
    /// would print the words of another state, and this case would fail.
    #[test]
    fn a_change_that_waits_is_made_by_the_host_where_the_roots_are_the_accounts_own() {
        let person = konsole_person(Some(RC)).on_own_roots();
        person.install(KONSOLE);
        let daemon = Running::named(&person, "kr-controller");
        for host_runs in [false, true] {
            if host_runs {
                name_as_holder(&person, &daemon);
            }
            for (pending, what) in [(Pending::Install, "install"), (Pending::Remove, "removal")] {
                waits_for_the_program(&person, pending);
                let said = status(&person);
                let line = pending_line(&said);
                let own = format!("Konsole ({what})");
                if host_runs {
                    assert!(
                        line.contains(&format!("pending: applies when you quit {own}")),
                        "a host runs {what}: {said}"
                    );
                    assert!(
                        !line.contains("no KalaReach host runs")
                            && !line.contains("roots of its own")
                            && !line.contains("with these roots")
                            && !line.contains("kr host restart"),
                        "a host runs {what}: {said}"
                    );
                } else {
                    assert!(
                        line.contains(&format!("{own} is not made, for no KalaReach host runs"))
                            && line.contains("kr host restart")
                            && line.contains("kr host terminal-profile apply"),
                        "no host {what}: {said}"
                    );
                    assert!(
                        !line.contains("roots of its own")
                            && !line.contains("with these roots")
                            && !line.contains("applies when you quit"),
                        "no host {what}: {said}"
                    );
                }
            }
        }
    }

    /// A profile that is the program's default gets, in `status`, the sentence that says to quit the
    /// program first above the commands that put the earlier default back; a profile that never was
    /// the default gets neither.
    #[test]
    fn status_says_to_quit_the_program_first_above_the_commands_that_put_the_default_back() {
        let person = konsole_person(Some(RC));
        person.install(KONSOLE);
        let before = status(&person);
        assert!(
            !before.contains(LEAD_IN),
            "no default was made, so nothing is to be put back: {before}"
        );

        assert_eq!(person.make(KONSOLE, &gates_hold()), Defaulting::Made);
        waits_for_the_program(&person, Pending::Remove);
        let said = status(&person);
        let lines: Vec<&str> = said.lines().collect();
        let at = lines
            .iter()
            .position(|line| line.contains(LEAD_IN))
            .unwrap_or_else(|| panic!("the sentence above the commands: {said}"));
        assert!(
            lines
                .get(at + 1)
                .is_some_and(|line| line.contains("set the line DefaultProfile=Mine.profile")),
            "the command is the line below the sentence: {said}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.trim_start().starts_with("pending:")),
            "the removal that waits is shown too: {said}"
        );
    }
}

/// No default is written for Windows Terminal, whatever the gates say and whether or not the record
/// names a profile for it.
#[test]
fn windows_terminal_gets_no_default() {
    let person = Person::new("konsole");
    assert!(!profile::defaults::writes_a_default(
        ProfileTerminal::WindowsTerminal
    ));
    assert_eq!(
        person.make(ProfileTerminal::WindowsTerminal, &gates_hold()),
        Defaulting::Not(NoDefault::NotWritten)
    );
    assert!(person.recorded(ProfileTerminal::WindowsTerminal).is_none());
}

// GNOME Terminal and Ptyxis.

/// How one of the two applications keeps its profiles and its default.
struct Application {
    terminal: ProfileTerminal,
    program: &'static str,
    list_schema: &'static str,
    list_key: &'static str,
    default_key: &'static str,
    profile_schema: &'static str,
    profile_path: fn(&str) -> String,
    name_key: &'static str,
    /// Two profiles of the person's own: the default, and another.
    theirs: [&'static str; 2],
    /// A key of a profile that kr does not write, and a value the person gave it.
    look_key: &'static str,
    look_value: &'static str,
}

const GNOME: Application = Application {
    terminal: ProfileTerminal::GnomeTerminal,
    program: "gnome-terminal",
    list_schema: "org.gnome.Terminal.ProfilesList",
    list_key: "list",
    default_key: "default",
    profile_schema: "org.gnome.Terminal.Legacy.Profile",
    profile_path: |uuid| format!("/org/gnome/terminal/legacy/profiles:/:{uuid}/"),
    name_key: "visible-name",
    theirs: [
        "b1dcc9dd-5262-4d8d-a863-c897e6d979b9",
        "c2edd0ee-6373-4e9e-b974-d908f7e080ca",
    ],
    look_key: "font",
    look_value: "'Monospace 14'",
};

const PTYXIS: Application = Application {
    terminal: ProfileTerminal::Ptyxis,
    program: "ptyxis",
    list_schema: "org.gnome.Ptyxis",
    list_key: "profile-uuids",
    default_key: "default-profile-uuid",
    profile_schema: "org.gnome.Ptyxis.Profile",
    profile_path: |uuid| format!("/org/gnome/Ptyxis/Profiles/{uuid}/"),
    name_key: "label",
    theirs: [
        "0123456789abcdef0123456789abcdef",
        "fedcba9876543210fedcba9876543210",
    ],
    look_key: "scrollback-lines",
    look_value: "4242",
};

/// A person who has the application and a keyfile settings backend of their own.
struct Settings {
    person: Person,
    application: &'static Application,
}

impl Settings {
    /// `None` where this machine cannot run the case.
    fn new(application: &'static Application) -> Option<Self> {
        let person = Person::new(application.program);
        let settings = Self {
            person,
            application,
        };
        let schemas = [
            settings.gsettings(&["list-schemas"]),
            settings.gsettings(&["list-relocatable-schemas"]),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
        let ready = schemas.lines().any(|line| line == application.list_schema)
            && schemas
                .lines()
                .any(|line| line == application.profile_schema);
        if !ready {
            assert!(
                std::env::var_os("KR_REQUIRE_LINUX_TERMINALS").is_none(),
                "KR_REQUIRE_LINUX_TERMINALS is set, and {} is not installed with gsettings here",
                application.program
            );
            eprintln!(
                "skipped: gsettings or the schema of {} is not installed here",
                application.program
            );
            return None;
        }
        settings.seed();
        Some(settings)
    }

    fn gsettings(&self, arguments: &[&str]) -> Option<String> {
        let tool = self.person.places().settings;
        let output = std::process::Command::new(&tool.program)
            .args(arguments)
            .envs(tool.environment.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn get(&self, target: &str, key: &str) -> String {
        self.gsettings(&["get", target, key])
            .unwrap_or_else(|| panic!("gsettings get {target} {key}"))
    }

    fn set(&self, target: &str, key: &str, value: &str) {
        self.gsettings(&["set", target, key, value])
            .unwrap_or_else(|| panic!("gsettings set {target} {key}"));
    }

    fn target(&self, uuid: &str) -> String {
        format!(
            "{}:{}",
            self.application.profile_schema,
            (self.application.profile_path)(uuid)
        )
    }

    fn default(&self) -> String {
        self.get(self.application.list_schema, self.application.default_key)
    }

    fn write_default(&self, uuid: &str) {
        self.set(
            self.application.list_schema,
            self.application.default_key,
            &format!("'{uuid}'"),
        );
    }

    /// The application once the person has used it: two profiles of their own, the first of which
    /// is the default and has a look of its own.
    fn seed(&self) {
        let application = self.application;
        self.set(
            application.list_schema,
            application.list_key,
            &format!("['{}', '{}']", application.theirs[0], application.theirs[1]),
        );
        self.write_default(application.theirs[0]);
        for (index, uuid) in application.theirs.iter().enumerate() {
            self.set(
                &self.target(uuid),
                application.name_key,
                &format!("'Mine {index}'"),
            );
        }
        self.set(
            &self.target(application.theirs[0]),
            application.look_key,
            application.look_value,
        );
    }

    fn ours(&self) -> String {
        self.person
            .recorded(self.application.terminal)
            .and_then(|recorded| match recorded.wrote {
                profile::record::Wrote::Settings(wrote) => Some(wrote.list.member),
                _ => None,
            })
            .expect("the record names the profile")
    }

    fn each(case: impl Fn(&Self)) {
        for application in [&GNOME, &PTYXIS] {
            if let Some(settings) = Self::new(application) {
                case(&settings);
            }
        }
    }
}

/// The default goes to the profile, with the earlier one recorded and its look copied once; the
/// removal puts the default back and resets every key of the profile, the copied ones too.
#[test]
fn a_settings_default_is_made_with_the_look_and_put_back_by_a_removal() {
    Settings::each(|settings| {
        let terminal = settings.application.terminal;
        let theirs = settings.application.theirs[0];
        let their_look = settings.get(&settings.target(theirs), settings.application.look_key);
        settings.person.install(terminal);
        assert_eq!(
            settings.default(),
            format!("'{theirs}'"),
            "an install leaves it"
        );
        assert_eq!(
            settings.person.make(terminal, &gates_hold()),
            Defaulting::Made
        );
        let ours = settings.ours();
        assert_eq!(settings.default(), format!("'{ours}'"));
        assert_eq!(
            settings.get(&settings.target(&ours), settings.application.look_key),
            their_look,
            "the person's look comes with the profile"
        );
        let recorded = settings.person.recorded(terminal).expect("recorded");
        assert_eq!(
            recorded.defaults[0].was,
            EarlierDefault::Value(theirs.to_owned())
        );
        assert_eq!(settings.person.remove(terminal), Removed::Removed);
        assert_eq!(
            settings.default(),
            format!("'{theirs}'"),
            "the default is back"
        );
        assert_eq!(
            settings.get(&settings.target(theirs), settings.application.look_key),
            their_look,
            "their own look is as it was"
        );
        assert!(settings.person.recorded(terminal).is_none());
    });
}

/// An install again, after the default was made, keeps the look the default gave the profile and is
/// not refused as a profile that was changed: the copied keys stay and the install writes the three
/// it owns over themselves.
#[test]
fn a_settings_install_again_after_the_default_keeps_the_look() {
    Settings::each(|settings| {
        let terminal = settings.application.terminal;
        let theirs = settings.application.theirs[0];
        let their_look = settings.get(&settings.target(theirs), settings.application.look_key);
        settings.person.install(terminal);
        assert_eq!(
            settings.person.make(terminal, &gates_hold()),
            Defaulting::Made
        );
        let ours = settings.ours();
        settings.person.install(terminal);
        assert_eq!(
            settings.get(&settings.target(&ours), settings.application.look_key),
            their_look,
            "the look stays through an install again"
        );
        assert_eq!(
            settings.default(),
            format!("'{ours}'"),
            "and so does the default"
        );
        assert_eq!(settings.person.remove(terminal), Removed::Removed);
        assert_eq!(settings.default(), format!("'{theirs}'"));
    });
}

/// An earlier default that is gone is not put back where it would dangle: the removal writes the
/// first profile that is there.
#[test]
fn an_earlier_default_that_is_gone_gives_a_valid_default() {
    Settings::each(|settings| {
        let terminal = settings.application.terminal;
        let [first, second] = settings.application.theirs;
        settings.person.install(terminal);
        assert_eq!(
            settings.person.make(terminal, &gates_hold()),
            Defaulting::Made
        );
        let ours = settings.ours();
        settings.set(
            settings.application.list_schema,
            settings.application.list_key,
            &format!("['{second}', '{ours}']"),
        );
        let places = settings.person.places();
        let ends = settings
            .person
            .held(|held| restore_defaults(held, terminal, &places).expect("restores"));
        assert_eq!(ends, vec![KeyEnd::EarlierGone(Some(second.to_owned()))]);
        assert_eq!(settings.default(), format!("'{second}'"));
        let _ = first;
    });
}

/// An earlier default that starts a command of its own is no default, and the default is not
/// touched.
#[test]
fn a_settings_default_whose_earlier_profile_starts_a_command_is_not_made() {
    Settings::each(|settings| {
        let terminal = settings.application.terminal;
        let theirs = settings.application.theirs[0];
        settings.set(&settings.target(theirs), "use-custom-command", "true");
        settings.person.install(terminal);
        assert_eq!(
            settings.person.make(terminal, &gates_hold()),
            Defaulting::Not(NoDefault::EarlierDefaultStarts(Start::Command))
        );
        assert_eq!(settings.default(), format!("'{theirs}'"));
    });
}
