//! The optional terminal profile: one profile named `KalaReach`
//! in one terminal application's own profile mechanism, whose command is `kr new --attach
//! --or-shell`, written without touching the person's other profiles or their shell startup
//! files, and taken out again by the record alone.
//!
//! Two kinds of case. The writer cases call the library with a home description of their own, for
//! each terminal application whose profile is a file, and run on every platform, so the formats are
//! checked wherever the suite runs. The command cases run the real `kr` and only for the terminal
//! application of their platform.
//!
//! `defaults` reads the user's own preferences whatever `HOME` says, so the command cases name the
//! preference files of the person's home in `KR_TERMINAL_PREFERENCES_DIR` (its `domains`
//! directory, with a file for each of Terminal's and iTerm2's domains where a case needs one).
//! Only a build with the `testing` feature of kr-shell-integration reads that variable. The `kr`
//! these cases start has the feature, through kr-cli's development dependency on that crate, and no
//! shipped build does; one case runs a release build of `kr` to show that it ignores the variable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kr_shell_integration::host::terminal_profile::record::{
    PROFILE_RECORD_NAME, PROFILE_WRITTEN, ProfileRecord, Wrote,
};
use kr_shell_integration::host::terminal_profile::{
    self as profile, Place, ProfileError, ProfileHome, ProfileTerminal, Removed,
};

#[path = "support/program_table.rs"]
mod program_table;
mod support;

/// A terminal application whose profile is a file, and what a test does to its places.
struct Application {
    terminal: ProfileTerminal,
    /// Puts the application on the person's machine.
    install: fn(&Person),
    /// The profile file the application reads.
    profile: fn(&Person) -> PathBuf,
    /// A profile of the person's own, and the default it leaves.
    seed: fn(&Person),
    /// Makes the profile kr wrote the application's default, or puts the default back to the
    /// person's own; `None` where this platform cannot do it for the application.
    default: Option<fn(&Person, bool)>,
}

/// Makes the iTerm2 profile kr wrote iTerm2's default, or the person's own profile its default.
///
/// The preference is written to a file of this test's own, by path, which is not the person's
/// domain.
fn iterm2_default(person: &Person, ours: bool) {
    let preferences = person.home.join("domains/com.googlecode.iterm2");
    std::fs::create_dir_all(preferences.parent().expect("a directory")).expect("a directory");
    let guid = if ours {
        let text = std::fs::read_to_string(
            person
                .home
                .join("Library/Application Support/iTerm2/DynamicProfiles/KalaReach.json"),
        )
        .expect("the profile");
        let document: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        document["Profiles"][0]["Guid"]
            .as_str()
            .expect("a Guid")
            .to_owned()
    } else {
        "THE-PERSONS-OWN".to_owned()
    };
    let status = std::process::Command::new("/usr/bin/defaults")
        .args(["write"])
        .arg(&preferences)
        .args(["Default Bookmark Guid", "-string", &guid])
        .status()
        .expect("defaults runs");
    assert!(
        status.success(),
        "defaults wrote the file of this test's own"
    );
}

/// Preferences with nothing in them.
#[cfg(target_os = "macos")]
const EMPTY_PREFERENCES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict/></plist>
"#;

/// Every application whose profile is a file, on every platform.
fn applications() -> Vec<Application> {
    vec![
        Application {
            terminal: ProfileTerminal::Konsole,
            install: |person| {
                std::fs::write(person.programs.join("konsole"), b"#!/bin/sh\n").expect("a program");
            },
            profile: |person| person.home.join(".local/share/konsole/KalaReach.profile"),
            seed: |person| {
                let konsole = person.home.join(".local/share/konsole");
                std::fs::create_dir_all(&konsole).expect("Konsole's directory");
                std::fs::write(konsole.join("Shell.profile"), "[General]\nName=Shell\n")
                    .expect("a profile");
                std::fs::create_dir_all(person.home.join(".config")).expect("a directory");
                std::fs::write(
                    person.home.join(".config/konsolerc"),
                    "[Desktop Entry]\nDefaultProfile=Shell.profile\n",
                )
                .expect("Konsole's settings");
            },
            default: Some(|person, ours| {
                let which = if ours {
                    "KalaReach.profile"
                } else {
                    "Shell.profile"
                };
                std::fs::write(
                    person.home.join(".config/konsolerc"),
                    format!("[Desktop Entry]\nDefaultProfile={which}\n"),
                )
                .expect("Konsole's settings");
            }),
        },
        Application {
            terminal: ProfileTerminal::Iterm2,
            install: |person| {
                std::fs::create_dir_all(person.home.join("Applications/iTerm.app"))
                    .expect("the application");
            },
            profile: |person| {
                person
                    .home
                    .join("Library/Application Support/iTerm2/DynamicProfiles/KalaReach.json")
            },
            seed: |person| {
                let folder = person
                    .home
                    .join("Library/Application Support/iTerm2/DynamicProfiles");
                std::fs::create_dir_all(&folder).expect("iTerm2's folder");
                std::fs::write(folder.join("mine.json"), "{\"Profiles\":[]}\n").expect("a profile");
            },
            default: if cfg!(target_os = "macos") {
                Some(iterm2_default)
            } else {
                None
            },
        },
        Application {
            terminal: ProfileTerminal::WindowsTerminal,
            install: |person| {
                std::fs::write(person.programs.join("wt.exe"), b"").expect("a program");
            },
            profile: |person| {
                person.home.join(
                    "AppData/Local/Microsoft/Windows Terminal/Fragments/KalaReach/kalareach.json",
                )
            },
            seed: |person| {
                let other = person
                    .home
                    .join("AppData/Local/Microsoft/Windows Terminal/Fragments/Other");
                std::fs::create_dir_all(&other).expect("a fragment folder");
                std::fs::write(other.join("other.json"), "{\"profiles\":[]}\n")
                    .expect("a fragment");
                std::fs::write(
                    person
                        .home
                        .join("AppData/Local/Microsoft/Windows Terminal/settings.json"),
                    "{\"defaultProfile\": \"Ubuntu\"}\n",
                )
                .expect("settings");
            },
            default: Some(|person, ours| {
                let which = if ours { "KalaReach" } else { "Ubuntu" };
                std::fs::write(
                    person
                        .home
                        .join("AppData/Local/Microsoft/Windows Terminal/settings.json"),
                    format!("// the person's settings\n{{\"defaultProfile\": \"{which}\"}}\n"),
                )
                .expect("settings");
            }),
        },
    ]
}

/// The command a profile runs in these cases: a `kr` in a directory whose name holds a space, as
/// the macOS store's does.
fn command_in(directory: &Path) -> Vec<String> {
    [
        directory
            .join("kr dir")
            .join("kr")
            .to_str()
            .expect("a path that is text"),
        "new",
        "--attach",
        "--or-shell",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The directories a store's path can hold in these cases: a space, as the macOS store's does
/// (`~/Library/Application Support`), a single quote, and a double quote.
const HARD_DIRECTORIES: [&str; 3] = ["Application Support", "it's here", "say \"hi\" here"];

/// The directories a store's path can hold for the command that a person's login shell reads: those
/// above, and a variable's name, a backslash, two backslashes, a backslash before a quote, and a
/// `!`, which a login shell of another family reads as its own. Konsole refuses a `$`, so the other
/// terminals do not take these.
#[cfg(unix)]
const LOGIN_SHELL_DIRECTORIES: [&str; 8] = [
    "Application Support",
    "it's here",
    "say \"hi\" here",
    "pay $HOME here",
    r"back\slash",
    r"two\\slashes",
    r"slash\'quote",
    "bang!x here",
];

/// Writes `script` to `program` as an executable, by a process of its own: a file this process
/// holds open for writing while another thread starts a child cannot be run until that child has
/// started its own program.
#[cfg(unix)]
fn write_program(program: &Path, script: &str) {
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"printf '%s' "$1" > "$2" && chmod 755 "$2""#)
        .arg("write-program")
        .arg(script)
        .arg(program)
        .status()
        .expect("a shell to write the program");
    assert!(status.success(), "the program was written: {status:?}");
}

/// The command of a profile whose `kr` is in `directory` under `root`. Where there is a shell, the
/// program is there and prints the words it was started with, so that a case can run the command
/// and read the words back.
fn hard_command(root: &Path, directory: &str) -> Vec<String> {
    let program = root.join(directory).join("kr");
    #[cfg(unix)]
    {
        std::fs::create_dir_all(program.parent().expect("a directory")).expect("a directory");
        write_program(&program, "#!/bin/sh\nprintf '%s\\0' \"$0\" \"$@\"\n");
    }
    [
        program.to_str().expect("a path that is text"),
        "new",
        "--attach",
        "--or-shell",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The shells a person's profile command can be read by here: the system's own.
#[cfg(unix)]
fn shells() -> Vec<&'static str> {
    let found: Vec<&str> = ["/bin/sh", "/bin/bash", "/bin/zsh"]
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect();
    assert!(found.contains(&"/bin/sh"), "a system has a shell");
    found
}

/// The shells a person's login can be that are installed here: the system's own, then the shells a
/// person adds (fish is where a package manager puts it). Terminal gives the command to the login
/// shell, and these read single quotes in two families: the Bourne family and zsh, and fish and csh
/// (whose rules for a backslash and for `!` differ).
#[cfg(unix)]
fn login_shells() -> Vec<&'static str> {
    [
        "/bin/sh",
        "/bin/bash",
        "/bin/zsh",
        "/bin/ksh",
        "/bin/dash",
        "/bin/tcsh",
        "/bin/csh",
        "/usr/bin/fish",
        "/usr/local/bin/fish",
        "/opt/homebrew/bin/fish",
    ]
    .into_iter()
    .filter(|shell| Path::new(shell).exists())
    .collect()
}

/// Says where a run has no fish to read the command: the command is then not read by fish's own
/// parser in that run, and the run says so.
#[cfg(unix)]
fn say_when_fish_is_missing() {
    if !login_shells().iter().any(|shell| shell.ends_with("/fish")) {
        eprintln!("fish is not installed here: the command is not read by fish's own parser");
    }
}

/// The words a program of `hard_command` was started with when a shell runs `script` with `home` as
/// its home, then whatever else came of the run: the text the script printed after the program
/// (what ran after it, if the program did not replace the shell) and, where the shell failed, its
/// exit status and complaint. A case compares the whole with the command, so that any of them
/// fails it at its own assertion.
#[cfg(unix)]
fn run_in_shell(shell: &str, script: &str, home: &Path) -> Vec<String> {
    let output = std::process::Command::new(shell)
        .args(["-c", script])
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("a shell runs");
    let mut words: Vec<String> = output
        .stdout
        .split(|byte| *byte == 0)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect();
    // The program ends each word with a NUL: what follows the last NUL is not one of its words.
    let after = words.pop().unwrap_or_default();
    if !after.is_empty() {
        words.push(format!("then printed {after:?}"));
    }
    if !output.status.success() {
        words.push(format!(
            "{shell} failed with {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    words
}

/// What each of the system's shells reads `text` as: the shell and the words. None where there is
/// no shell to read it by: on a host with no Unix shell (Windows), a case that reads by these
/// shells reads nothing, and the pins of the quoting in the library are what check it there.
fn read_by_shells(text: &str, home: &Path) -> Vec<(&'static str, Vec<String>)> {
    #[cfg(unix)]
    {
        shells()
            .into_iter()
            .map(|shell| (shell, run_in_shell(shell, text, home)))
            .collect()
    }
    #[cfg(not(unix))]
    {
        let _ = (text, home);
        Vec::new()
    }
}

/// What each login shell installed here reads `text` as: the shell and the words.
#[cfg(unix)]
fn read_by_login_shells(text: &str, home: &Path) -> Vec<(&'static str, Vec<String>)> {
    login_shells()
        .into_iter()
        .map(|shell| (shell, run_in_shell(shell, text, home)))
        .collect()
}

/// The words of a Windows command line, read by the standard argument parser: a double quote
/// wraps words with spaces in them, a quote is escaped with a backslash, and the backslashes before
/// a quote are halved.
fn windows_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut backslashes = 0_usize;
    for character in line.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                word.extend(std::iter::repeat_n('\\', backslashes / 2));
                if backslashes % 2 == 1 {
                    word.push('"');
                } else {
                    quoted = !quoted;
                }
                backslashes = 0;
                started = true;
            }
            ' ' | '\t' if !quoted => {
                word.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            other => {
                word.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                word.push(other);
                started = true;
            }
        }
    }
    word.extend(std::iter::repeat_n('\\', backslashes));
    if started {
        words.push(word);
    }
    words
}

/// The text of a value in a KDE configuration file: the escapes the file's syntax has are read.
fn kconfig_text(value: &str) -> String {
    let mut text = String::new();
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        text.push(match characters.next() {
            Some('s') => ' ',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some(other) => other,
            None => '\\',
        });
    }
    text
}

/// What a person has on their machine: a home, the directories programs are found in, and the
/// installation's own directories.
///
/// Every person looks at the machine's table of processes for as long as the case lives; a person
/// made for a case that starts a program holds it alone.
struct Person {
    /// The case's hold on the machine's table of processes. A program that a case starts is ended
    /// before its person is dropped, so the table is let go of only when the program is gone from it.
    _table: program_table::Hold<'static>,
    /// The home directory.
    home: PathBuf,
    /// A directory a stand-in for a program is put in.
    programs: PathBuf,
    // Declared last: the directory is removed after every field above has let go of its files.
    /// The host's directories, which hold the record.
    tree: kr_ipc::testing::TempHost,
}

impl Person {
    /// A person with a home of their own and no terminal application installed.
    fn new() -> Self {
        Self::holding(program_table::MACHINE.look())
    }

    /// A person for a case that starts a program under a terminal application's name: the case runs
    /// with no other case looking at the table of processes.
    #[cfg(target_os = "macos")]
    fn alone() -> Self {
        Self::holding(program_table::MACHINE.alone())
    }

    /// Whether the person holds the machine's table of processes alone, as a case that starts a
    /// program under a terminal application's name must.
    #[cfg(target_os = "macos")]
    fn is_alone(&self) -> bool {
        self._table.is_alone()
    }

    fn holding(table: program_table::Hold<'static>) -> Self {
        let tree = kr_ipc::testing::TempHost::create();
        let home = tree.root().join("home");
        let programs = tree.root().join("programs");
        for directory in [&home, &programs] {
            std::fs::create_dir_all(directory).expect("a directory");
        }
        // The preferences of this person's own, which `defaults` reads by path: with none there, a
        // read of the domain fails, which is not what a person with no profile of their own has.
        #[cfg(target_os = "macos")]
        {
            std::fs::create_dir_all(home.join("domains")).expect("a directory");
            for domain in ["com.googlecode.iterm2", "com.apple.Terminal"] {
                std::fs::write(
                    home.join("domains").join(format!("{domain}.plist")),
                    EMPTY_PREFERENCES,
                )
                .expect("preferences");
            }
        }
        Self {
            _table: table,
            tree,
            home,
            programs,
        }
    }

    /// The same person, with the application installed.
    fn with(application: &Application) -> Self {
        let person = Self::new();
        (application.install)(&person);
        person
    }

    fn places(&self) -> ProfileHome {
        ProfileHome::under(&self.home, vec![self.programs.clone()])
    }

    fn record(&self) -> ProfileRecord {
        ProfileRecord::in_state_directory(self.tree.paths().state_root())
    }

    /// Everything under the home and the state directory, with each file's contents.
    fn everything(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut found = BTreeMap::new();
        for root in [&self.home, self.tree.paths().state_root()] {
            collect(root, root, &mut found);
        }
        found
    }

    /// The home alone.
    fn home_only(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut found = BTreeMap::new();
        collect(&self.home, &self.home, &mut found);
        found
    }

    /// Installs a profile as the command does: the writers' lock and the record held for the whole
    /// install.
    fn install(&self, terminal: ProfileTerminal, command: &[String]) -> Result<(), ProfileError> {
        // An application that is not there is refused before anything is held or written.
        if !profile::is_present(terminal, &self.places()) {
            return Err(ProfileError::NotInstalled(terminal));
        }
        let writers = kr_cli::barrier::hold(self.tree.paths()).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &PROFILE_WRITTEN).expect("a permit");
        let record = self.record();
        let held = record.hold(&permit).expect("holds the record");
        let recorded = held.profile(terminal)?;
        let plan = profile::plan(terminal, &self.places(), command, recorded.as_ref())?;
        profile::install(&held, &plan)
    }

    /// Removes a profile as the command does.
    fn remove(&self, terminal: ProfileTerminal) -> Result<Removed, ProfileError> {
        let writers = kr_cli::barrier::hold(self.tree.paths()).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &PROFILE_WRITTEN).expect("a permit");
        let record = self.record();
        let held = record.hold(&permit).expect("holds the record");
        profile::remove(&held, terminal, &self.places())
    }
}

/// Every file and directory under `directory`, by its path from `root`; a file with its bytes.
fn collect(root: &Path, directory: &Path, found: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .expect("under the root")
            .to_path_buf();
        if path.is_dir() {
            found.insert(relative, None);
            collect(root, &path, found);
        } else {
            found.insert(
                relative,
                Some(std::fs::read(&path).expect("a readable file")),
            );
        }
    }
}

/// KR-REQ-01.21, KR-REQ-07.42: an install adds the profile file and nothing else to a home that
/// has profiles of its own, leaves those profiles and the default as they were, records what it
/// wrote, and a removal puts the home back as it was.
#[test]
fn an_install_adds_one_file_and_a_removal_puts_the_home_back() {
    for application in applications() {
        let person = Person::with(&application);
        (application.seed)(&person);
        let command = command_in(person.tree.root());
        let before = person.home_only();

        person
            .install(application.terminal, &command)
            .expect("installs");

        let mut expected = before.clone();
        let file = (application.profile)(&person);
        let text = std::fs::read(&file).expect("the profile is written");
        let relative = file
            .strip_prefix(&person.home)
            .expect("in the home")
            .to_path_buf();
        // The directories the install made on the way to the file are new too.
        for directory in relative.ancestors().skip(1) {
            if !directory.as_os_str().is_empty() && !before.contains_key(directory) {
                expected.insert(directory.to_path_buf(), None);
            }
        }
        expected.insert(relative, Some(text));
        assert_eq!(
            person.home_only(),
            expected,
            "{:?}: the home gains the profile file alone",
            application.terminal
        );
        let recorded = person.record().profiles().expect("the record reads");
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].terminal, application.terminal);
        assert_eq!(recorded[0].command, command);
        assert!(matches!(recorded[0].wrote, Wrote::File(_)));
        let state = person.tree.paths().state_root().to_path_buf();
        assert!(
            state.join(PROFILE_RECORD_NAME).is_file(),
            "the record is in the state root"
        );
        assert!(
            state
                .join(format!(".{PROFILE_RECORD_NAME}.kalareach-lock"))
                .is_file(),
            "and its lock beside it"
        );

        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::Removed
        );
        assert_eq!(
            person.home_only(),
            before,
            "{:?}: the home is as it was",
            application.terminal
        );
        assert!(person.record().profiles().expect("reads").is_empty());
    }
}

/// KR-REQ-01.21: the command a profile file holds reads back, by the rule of the terminal that
/// reads it, as the program's own path whole and the arguments, whatever the store's path holds: a
/// space (the macOS store's does), a single quote or a double quote. Konsole and iTerm2 read the
/// words of a shell, which the system's own shells read here; Windows Terminal reads a Windows
/// command line.
#[test]
fn the_command_of_a_profile_file_reads_back_whole_from_a_path_with_a_space_or_a_quote() {
    for directory in HARD_DIRECTORIES {
        for application in applications() {
            let person = Person::with(&application);
            let command = hard_command(person.tree.root(), directory);
            person
                .install(application.terminal, &command)
                .expect("installs");
            let text =
                std::fs::read_to_string((application.profile)(&person)).expect("the profile");
            let document = || serde_json::from_str::<serde_json::Value>(&text).expect("JSON");
            // Each reading of the command: who read it, and the words they read.
            let readings: Vec<(&str, Vec<String>)> = match application.terminal {
                ProfileTerminal::Konsole => {
                    let value = text
                        .lines()
                        .find_map(|line| line.strip_prefix("Command="))
                        .expect("a command");
                    read_by_shells(&kconfig_text(value), &person.home)
                }
                ProfileTerminal::Iterm2 => {
                    let value = document()["Profiles"][0]["Command"].clone();
                    read_by_shells(value.as_str().expect("a command"), &person.home)
                }
                ProfileTerminal::WindowsTerminal => {
                    let value = document()["profiles"][0]["commandline"].clone();
                    vec![(
                        "the Windows argument parser",
                        windows_words(value.as_str().expect("a command line")),
                    )]
                }
                other => panic!("{other:?} is not a profile file"),
            };
            for (reader, words) in readings {
                assert_eq!(
                    words, command,
                    "{:?} in {directory}: {reader}",
                    application.terminal
                );
            }
        }
    }
}

/// KR-REQ-01.21: the command GNOME Terminal and Ptyxis are given in their settings, which parse it
/// as the words of a shell, reads back as the program's own path whole and the arguments, whatever
/// the store's path holds. The settings tool is a stand-in that answers the reads a plan makes, so
/// that the case reads the value the plan would set, in the tool's own text form.
#[cfg(unix)]
#[test]
fn the_command_of_a_profile_in_settings_reads_back_whole_from_a_path_with_a_space_or_a_quote() {
    /// The string a GVariant text of one string holds.
    fn variant_text(text: &str) -> String {
        let inner = text
            .strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
            .expect("a string in single quotes");
        let mut value = String::new();
        let mut characters = inner.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                value.push(match characters.next().expect("an escaped character") {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                });
            } else {
                value.push(character);
            }
        }
        value
    }

    for directory in HARD_DIRECTORIES {
        for (terminal, program) in [
            (ProfileTerminal::GnomeTerminal, "gnome-terminal"),
            (ProfileTerminal::Ptyxis, "ptyxis"),
        ] {
            let person = Person::new();
            std::fs::write(person.programs.join(program), b"").expect("a program");
            let tool = person.programs.join("gsettings");
            write_program(
                &tool,
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                 list-schemas) echo org.gnome.Terminal.ProfilesList; echo org.gnome.Ptyxis;;\n\
                 list-relocatable-schemas) echo org.gnome.Terminal.Legacy.Profile; echo org.gnome.Ptyxis.Profile;;\n\
                 get) case \"$3\" in\n\
                 list|profile-uuids) echo \"['b1dcc9dd']\";;\n\
                 default|default-profile-uuid) echo \"'b1dcc9dd'\";;\n\
                 *) echo \"'Default'\";; esac;;\n\
                 esac\n",
            );
            let mut places = person.places();
            places.settings.program = tool;
            let command = hard_command(person.tree.root(), directory);
            let plan = profile::plan(terminal, &places, &command, None).expect("a plan");
            let Wrote::Settings(wrote) = plan.wrote else {
                panic!("{terminal:?} keeps its profile in settings");
            };
            let value = &wrote
                .keys
                .iter()
                .find(|key| key.key == "custom-command")
                .expect("the command key")
                .value;
            for (shell, words) in read_by_shells(&variant_text(value), &person.home) {
                assert_eq!(words, command, "{terminal:?} in {directory}: {shell}");
            }
        }
    }
}

/// KR-REQ-01.21: a home that has none of the application's directories gets them made for the
/// profile, and a removal takes them away again with the profile, because kr made them and they
/// are empty.
#[test]
fn directories_the_install_made_go_with_the_profile() {
    for application in applications() {
        let person = Person::with(&application);
        let before = person.home_only();
        person
            .install(application.terminal, &command_in(person.tree.root()))
            .expect("installs");
        assert!((application.profile)(&person).is_file());
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::Removed
        );
        assert_eq!(
            person.home_only(),
            before,
            "{:?}: nothing is left behind",
            application.terminal
        );
    }
}

/// A directory the install made is not removed once the person has put something in it.
#[test]
fn a_directory_with_the_persons_own_file_in_it_stays() {
    for application in applications() {
        let person = Person::with(&application);
        person
            .install(application.terminal, &command_in(person.tree.root()))
            .expect("installs");
        let theirs = (application.profile)(&person)
            .parent()
            .expect("a directory")
            .join("theirs.txt");
        std::fs::write(&theirs, "theirs").expect("a file of their own");
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::Removed
        );
        assert!(
            theirs.is_file(),
            "{:?}: their file is theirs",
            application.terminal
        );
        assert!(!(application.profile)(&person).exists());
    }
}

/// KR-REQ-01.21: a terminal application that is not installed is refused, and nothing is written,
/// not even a directory.
#[test]
fn a_terminal_application_that_is_not_installed_is_refused_with_nothing_written() {
    for application in applications() {
        let person = Person::new();
        let before = person.everything();
        let command = command_in(person.tree.root());
        let refused = person.install(application.terminal, &command);
        assert!(
            matches!(refused, Err(ProfileError::NotInstalled(terminal)) if terminal == application.terminal),
            "{refused:?}"
        );
        let planned = profile::plan(application.terminal, &person.places(), &command, None);
        assert!(matches!(planned, Err(ProfileError::NotInstalled(_))));
        assert_eq!(person.everything(), before);
    }
}

/// A file at the profile's place that kr did not write is refused and left as it is, and the
/// record names nothing for it.
#[test]
fn a_profile_by_hand_at_the_place_is_refused_and_left() {
    for application in applications() {
        let person = Person::with(&application);
        (application.seed)(&person);
        let file = (application.profile)(&person);
        std::fs::create_dir_all(file.parent().expect("a directory")).expect("a directory");
        std::fs::write(&file, "by hand").expect("a profile by hand");
        let before = person.home_only();
        let refused = person.install(application.terminal, &command_in(person.tree.root()));
        assert!(
            matches!(refused, Err(ProfileError::Foreign { .. })),
            "{refused:?}"
        );
        assert_eq!(person.home_only(), before);
        assert!(person.record().profiles().expect("reads").is_empty());
        // Nor does a removal touch it: the record names nothing.
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::NotRecorded
        );
        assert_eq!(person.home_only(), before);
    }
}

/// KR-REQ-01.21: a profile that was changed after kr wrote it is left, named, and forgotten by the
/// record; an install over it is refused.
#[test]
fn a_profile_changed_after_it_was_written_is_left_and_forgotten() {
    for application in applications() {
        let person = Person::with(&application);
        let command = command_in(person.tree.root());
        person
            .install(application.terminal, &command)
            .expect("installs");
        std::fs::write((application.profile)(&person), "the person edits it").expect("edited");
        let before = person.home_only();

        let refused = person.install(application.terminal, &command);
        assert!(
            matches!(refused, Err(ProfileError::Changed { .. })),
            "{refused:?}"
        );
        assert_eq!(
            person.home_only(),
            before,
            "an install over it writes nothing"
        );

        let removed = person.remove(application.terminal).expect("removes");
        assert!(matches!(removed, Removed::Changed { .. }), "{removed:?}");
        assert_eq!(
            person.home_only(),
            before,
            "the changed file is as the person left it"
        );
        assert!(person.record().profiles().expect("reads").is_empty());
    }
}

/// A profile that is gone is written again by an install and forgotten by a removal.
#[test]
fn a_profile_that_is_gone_is_forgotten_and_can_be_written_again() {
    for application in applications() {
        let person = Person::with(&application);
        let command = command_in(person.tree.root());
        person
            .install(application.terminal, &command)
            .expect("installs");
        std::fs::remove_file((application.profile)(&person)).expect("the person deletes it");
        // Written again, with the record still naming it.
        person
            .install(application.terminal, &command)
            .expect("installs again");
        assert!((application.profile)(&person).is_file());
        std::fs::remove_file((application.profile)(&person)).expect("deleted again");
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::AlreadyGone
        );
        assert!(person.record().profiles().expect("reads").is_empty());
    }
}

/// KR-REQ-01.21: a profile that the person made the application's default (the install made none
/// here, so the record holds no earlier default to put back) is left on removal and the record keeps
/// it, and is taken out once another profile is the default.
#[test]
fn a_profile_that_is_the_default_is_left_and_kept_in_the_record() {
    for application in applications() {
        let Some(make_default) = application.default else {
            continue;
        };
        let person = Person::with(&application);
        (application.seed)(&person);
        person
            .install(application.terminal, &command_in(person.tree.root()))
            .expect("installs");
        make_default(&person, true);
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::Default
        );
        assert!(
            (application.profile)(&person).is_file(),
            "the profile is left"
        );
        assert_eq!(
            person.record().profiles().expect("reads").len(),
            1,
            "and kept in the record"
        );

        make_default(&person, false);
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::Removed
        );
        assert!(!(application.profile)(&person).exists());
    }
}

/// KR-REQ-01.21: a profile that cannot be looked at (the folder it is in cannot be searched) is not
/// a profile that changed: a removal fails and the record keeps it, and once it can be looked at
/// the removal takes it out.
#[cfg(unix)]
#[test]
fn a_profile_that_cannot_be_looked_at_is_neither_changed_nor_forgotten() {
    use std::os::unix::fs::PermissionsExt as _;
    // Root searches any folder.
    if rustix::process::getuid().is_root() {
        return;
    }
    for application in applications() {
        let person = Person::with(&application);
        (application.seed)(&person);
        person
            .install(application.terminal, &command_in(person.tree.root()))
            .expect("installs");
        let file = (application.profile)(&person);
        let folder = file.parent().expect("a folder").to_path_buf();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000))
            .expect("a folder nobody can search");
        let refused = person.remove(application.terminal);
        let recorded = person.record().profiles().expect("reads").len();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))
            .expect("the folder can be searched again");
        assert!(
            matches!(refused, Err(ProfileError::Io { .. })),
            "{:?}: {refused:?}",
            application.terminal
        );
        assert_eq!(
            recorded, 1,
            "{:?}: the record keeps it",
            application.terminal
        );
        assert!(file.is_file());
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::Removed
        );
        assert!(!file.exists());
    }
}

/// KR-REQ-01.21: a profile whose folder was replaced by a file is not there, so a removal forgets it
/// and leaves the file, where a profile that cannot be looked at keeps its record, and `status`
/// (what a dry run reports) says the same: the profile is missing and whether it is the default is
/// known.
#[test]
fn a_profile_whose_folder_became_a_file_is_gone() {
    for application in applications() {
        let person = Person::with(&application);
        (application.seed)(&person);
        person
            .install(application.terminal, &command_in(person.tree.root()))
            .expect("installs");
        let folder = (application.profile)(&person)
            .parent()
            .expect("a folder")
            .to_path_buf();
        std::fs::remove_dir_all(&folder).expect("the folder goes");
        std::fs::write(&folder, b"not a folder").expect("a file in its place");
        let status = profile::status(
            application.terminal,
            &person.places(),
            person
                .record()
                .profiles()
                .expect("reads")
                .into_iter()
                .next(),
        );
        assert_eq!(
            status.standing,
            Some(profile::Standing::Missing),
            "{:?}",
            application.terminal
        );
        assert!(
            status.default_known,
            "{:?}: no profile is no unknown default",
            application.terminal
        );
        assert_eq!(
            person.remove(application.terminal).expect("answers"),
            Removed::AlreadyGone,
            "{:?}",
            application.terminal
        );
        assert!(
            person.record().profiles().expect("reads").is_empty(),
            "{:?}: the record forgets it",
            application.terminal
        );
        assert_eq!(
            std::fs::read(&folder).expect("the file"),
            b"not a folder",
            "{:?}: and the file is left",
            application.terminal
        );
    }
}

/// KR-REQ-01.21: Windows Terminal's settings name the default profile by the identifier its
/// settings page writes, in a file with comments and trailing commas. Such a default is left on
/// removal. Settings that do not read stop the removal, with the profile left and the record kept:
/// what cannot be read is not taken to name another profile.
#[test]
fn windows_terminal_s_default_is_found_by_its_identifier_and_unreadable_settings_stop_a_removal() {
    let application = applications()
        .into_iter()
        .find(|application| application.terminal == ProfileTerminal::WindowsTerminal)
        .expect("Windows Terminal is in the list");
    let person = Person::with(&application);
    (application.seed)(&person);
    person
        .install(application.terminal, &command_in(person.tree.root()))
        .expect("installs");
    let file = (application.profile)(&person);
    let fragment: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).expect("the fragment")).expect("JSON");
    let guid = fragment["profiles"][0]["guid"]
        .as_str()
        .expect("an identifier")
        .to_owned();
    let settings = person
        .home
        .join("AppData/Local/Microsoft/Windows Terminal/settings.json");

    std::fs::write(
        &settings,
        format!(
            "\u{feff}// mine\n{{\n  /* the default */ \"defaultProfile\": \"{}\", // set in the page\n  \"list\": [1,],\n}}\n",
            guid.to_uppercase()
        ),
    )
    .expect("settings");
    assert_eq!(
        person.remove(application.terminal).expect("removes"),
        Removed::Default
    );
    assert!(file.is_file(), "the profile is left");
    assert_eq!(person.record().profiles().expect("reads").len(), 1);

    std::fs::write(&settings, "this is not json").expect("settings");
    let refused = person.remove(application.terminal);
    assert!(
        matches!(refused, Err(ProfileError::DefaultUnknown { .. })),
        "{refused:?}"
    );
    assert!(file.is_file(), "the profile is left");
    assert_eq!(
        person.record().profiles().expect("reads").len(),
        1,
        "and the record keeps it"
    );

    std::fs::write(&settings, "{\"defaultProfile\": \"Ubuntu\"}").expect("settings");
    assert_eq!(
        person.remove(application.terminal).expect("removes"),
        Removed::Removed
    );
    assert!(!file.exists());
}

/// KR-REQ-01.21: a profile the person saves between the plan of an install again and its write is
/// not overwritten: the write finds it changed, puts it back as it was, and the record keeps what
/// it named before.
#[test]
fn a_profile_saved_between_the_plan_and_the_write_is_not_overwritten() {
    for application in applications() {
        let person = Person::with(&application);
        (application.seed)(&person);
        person
            .install(application.terminal, &command_in(person.tree.root()))
            .expect("installs");
        let recorded_before = person.record().profiles().expect("reads");

        let writers = kr_cli::barrier::hold(person.tree.paths()).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &PROFILE_WRITTEN).expect("a permit");
        let record = person.record();
        let held = record.hold(&permit).expect("holds the record");
        let recorded = held.profile(application.terminal).expect("reads");
        let mut other_command = command_in(person.tree.root());
        other_command.push("--elsewhere".to_owned());
        let plan = profile::plan(
            application.terminal,
            &person.places(),
            &other_command,
            recorded.as_ref(),
        )
        .expect("a plan");
        // The person saves their own change after the plan.
        let file = (application.profile)(&person);
        std::fs::write(&file, "saved by the person after the plan").expect("saved");

        let written = profile::install(&held, &plan);
        assert!(
            matches!(written, Err(ProfileError::Changed { .. })),
            "{:?}: {written:?}",
            application.terminal
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("the file"),
            "saved by the person after the plan",
            "{:?}: the person's save is as they left it",
            application.terminal
        );
        drop(held);
        assert_eq!(
            person.record().profiles().expect("reads"),
            recorded_before,
            "{:?}: the record names what it did",
            application.terminal
        );
        let left: Vec<_> = person
            .home_only()
            .into_keys()
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(".kalareach-"))
            })
            .collect();
        assert!(left.is_empty(), "no temporary file is left: {left:?}");
    }
}

/// KR-REQ-01.21: what cannot be read is not taken for an answer. Konsole's settings that are there
/// and do not read stop a removal, which leaves the profile and keeps the record; so does a profile
/// file that cannot be read.
#[cfg(unix)]
#[test]
fn what_cannot_be_read_stops_a_removal_and_keeps_the_record() {
    use std::os::unix::fs::PermissionsExt as _;

    let application = applications()
        .into_iter()
        .find(|application| application.terminal == ProfileTerminal::Konsole)
        .expect("Konsole is in the list");
    let person = Person::with(&application);
    (application.seed)(&person);
    person
        .install(application.terminal, &command_in(person.tree.root()))
        .expect("installs");
    let file = (application.profile)(&person);

    // The settings that name the default are a directory: there, and unreadable as a file.
    let settings = person.home.join(".config/konsolerc");
    std::fs::remove_file(&settings).expect("removed");
    std::fs::create_dir(&settings).expect("a directory");
    let refused = person.remove(application.terminal);
    assert!(
        matches!(refused, Err(ProfileError::DefaultUnknown { .. })),
        "{refused:?}"
    );
    assert!(file.is_file(), "the profile is left");
    assert_eq!(person.record().profiles().expect("reads").len(), 1);
    std::fs::remove_dir(&settings).expect("removed");

    // The profile file itself cannot be read.
    if !rustix::process::getuid().is_root() {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("mode");
        let refused = person.remove(application.terminal);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("mode");
        assert!(
            matches!(refused, Err(ProfileError::Io { .. })),
            "{refused:?}"
        );
        assert!(file.is_file(), "the profile is left");
        assert_eq!(person.record().profiles().expect("reads").len(), 1);
    }
    assert_eq!(
        person.remove(application.terminal).expect("removes"),
        Removed::Removed
    );
}

/// An install again over an unchanged profile rewrites it, for a different command, and the record
/// follows the file.
#[test]
fn an_install_again_over_an_unchanged_profile_rewrites_it() {
    for application in applications() {
        let person = Person::with(&application);
        person
            .install(application.terminal, &command_in(person.tree.root()))
            .expect("installs");
        let other = command_in(&person.tree.root().join("elsewhere"));
        person
            .install(application.terminal, &other)
            .expect("installs again");
        let text = std::fs::read_to_string((application.profile)(&person)).expect("the profile");
        assert!(text.contains("elsewhere"), "{text}");
        assert_eq!(person.record().profiles().expect("reads")[0].command, other);
        assert_eq!(
            person.remove(application.terminal).expect("removes"),
            Removed::Removed,
            "the record matches the file"
        );
    }
}

/// iTerm2 keeps the identifier of a profile that is written again, because the profile is the same
/// profile to it.
#[test]
fn iterm2_keeps_the_identifier_of_a_profile_written_again() {
    let application = applications()
        .into_iter()
        .find(|application| application.terminal == ProfileTerminal::Iterm2)
        .expect("iTerm2 is listed");
    let person = Person::with(&application);
    let guid = |person: &Person| -> String {
        let text = std::fs::read_to_string((application.profile)(person)).expect("the profile");
        let document: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        document["Profiles"][0]["Guid"]
            .as_str()
            .expect("a Guid")
            .to_owned()
    };
    person
        .install(ProfileTerminal::Iterm2, &command_in(person.tree.root()))
        .expect("installs");
    let first = guid(&person);
    person
        .install(
            ProfileTerminal::Iterm2,
            &command_in(&person.tree.root().join("elsewhere")),
        )
        .expect("installs again");
    assert_eq!(guid(&person), first);
    assert!(!first.is_empty());
}

/// KR-REQ-01.21: installs and removals at once leave a profile if and only if the record names it.
#[test]
fn installs_and_removals_at_once_leave_no_profile_the_record_does_not_name() {
    let application = applications().remove(0);
    let person = Person::with(&application);
    let command = command_in(person.tree.root());
    std::thread::scope(|scope| {
        for round in 0..8 {
            let (person, command) = (&person, &command);
            scope.spawn(move || {
                for _ in 0..4 {
                    if round % 2 == 0 {
                        // Another thread may have installed already; the file is kr's, so the
                        // install rewrites it.
                        person
                            .install(ProfileTerminal::Konsole, command)
                            .expect("installs");
                    } else {
                        person.remove(ProfileTerminal::Konsole).expect("removes");
                    }
                }
            });
        }
    });
    let named = !person.record().profiles().expect("reads").is_empty();
    assert_eq!(
        (application.profile)(&person).exists(),
        named,
        "a profile exists if the record names it"
    );
    if named {
        person.remove(ProfileTerminal::Konsole).expect("removes");
    }
    assert!(!(application.profile)(&person).exists());
}

/// What a plan says it writes is the file.
#[test]
fn the_plan_names_the_file_it_writes() {
    for application in applications() {
        let person = Person::with(&application);
        let plan = profile::plan(
            application.terminal,
            &person.places(),
            &command_in(person.tree.root()),
            None,
        )
        .expect("a plan");
        assert_eq!(plan.place(), Place::File(&(application.profile)(&person)));
    }
}

/// The terminal application of this platform, for the command cases, and what a person's machine
/// needs for it to be found by the real `kr`.
mod command {
    use super::*;

    /// The first application of this platform whose profile is a file, which the command cases
    /// write for. On Linux that is Konsole: GNOME Terminal and Ptyxis keep theirs in settings, and
    /// `terminal_profile_settings.rs` runs them.
    fn application() -> Option<Application> {
        ProfileTerminal::on_this_platform()
            .iter()
            .find_map(|terminal| {
                applications()
                    .into_iter()
                    .find(|application| application.terminal == *terminal)
            })
    }

    /// The id the command takes for that application.
    fn this_platform() -> Option<&'static str> {
        application().map(|application| application.terminal.id())
    }

    /// What `status --json` says of one application.
    fn listed<'a>(status: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
        status["terminals"]
            .as_array()
            .and_then(|terminals| terminals.iter().find(|each| each["terminal"] == id))
            .unwrap_or_else(|| panic!("{id} is listed: {status}"))
    }

    /// A `kr host terminal-profile` run for a person, with their home and the host's directories,
    /// and the programs they have on their path.
    fn run(person: &Person, arguments: &[&str]) -> (std::process::Output, String) {
        run_with(person, arguments, &[])
    }

    /// [`run`] with some of its environment set otherwise, each as `(name, value)`.
    fn run_with(
        person: &Person,
        arguments: &[&str],
        otherwise: &[(&str, &std::ffi::OsStr)],
    ) -> (std::process::Output, String) {
        // `defaults` ignores HOME: the preferences are this person's own files, never the
        // runner's.
        run_program(
            &support::kr(),
            person,
            arguments,
            Some(person.home.join("domains").as_os_str()),
            otherwise,
        )
    }

    /// `program` run for a person as [`run`] does, with the preferences variable set to
    /// `preferences` where there is one, and the rest of the environment set otherwise.
    fn run_program(
        program: &Path,
        person: &Person,
        arguments: &[&str],
        preferences: Option<&std::ffi::OsStr>,
        otherwise: &[(&str, &std::ffi::OsStr)],
    ) -> (std::process::Output, String) {
        let mut command = std::process::Command::new(program);
        command
            .args(["host", "terminal-profile"])
            .args(arguments)
            .env_clear()
            // Only the person's own programs: what the machine this runs on has installed is not
            // what is being asked about.
            .env("PATH", &person.programs)
            .env("HOME", &person.home)
            .env("USERPROFILE", &person.home)
            .env("LOCALAPPDATA", person.home.join("AppData/Local"))
            .env("SHELL", "/bin/sh")
            .env("KR_RUNTIME_DIR", person.tree.paths().runtime_root())
            .env("KR_STATE_DIR", person.tree.paths().state_root())
            .current_dir(&person.home)
            .stdin(std::process::Stdio::null());
        if let Some(preferences) = preferences {
            command.env(
                kr_shell_integration::host::terminal_profile::PREFERENCES_DIRECTORY_VARIABLE,
                preferences,
            );
        }
        for (name, value) in otherwise {
            command.env(name, value);
        }
        let output = command.output().expect("kr runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output, said)
    }

    /// The JSON a run printed.
    fn document(output: &std::process::Output) -> serde_json::Value {
        serde_json::from_slice(&output.stdout).expect("a JSON document")
    }

    /// KR-REQ-01.21, KR-REQ-26.04: a run that names a directory of preferences of its own is confined
    /// to its home, and it never reads the variable as unset. An empty value, a relative one and one
    /// outside the home are refused with nothing read or written; and a record made by a run that was
    /// not confined, which names a profile outside the home, is left alone whatever the preferences
    /// the confined run reads say (an empty file of its own must never permit the removal of the
    /// person's real default profile).
    #[test]
    fn a_run_confined_to_its_home_refuses_a_bad_directory_and_a_record_outside_it() {
        let Some(application) = application() else {
            return;
        };
        let id = application.terminal.id();
        let person = Person::with(&application);
        (application.seed)(&person);
        let variable = kr_shell_integration::host::terminal_profile::PREFERENCES_DIRECTORY_VARIABLE;

        // A bad value is refused, not read as unset: nothing is written.
        let before = person.everything();
        let outside = person.tree.root().join("outside");
        for bad in [
            std::ffi::OsString::new(),
            "relative/domains".into(),
            outside.clone().into_os_string(),
        ] {
            for arguments in [&["install", id][..], &["status"][..]] {
                let (output, said) = run_with(&person, arguments, &[(variable, &bad)]);
                assert_eq!(
                    output.status.code(),
                    Some(2),
                    "{bad:?} {arguments:?}: {said}"
                );
                assert!(said.contains(variable), "{bad:?}: {said}");
            }
        }
        assert_eq!(person.everything(), before, "and nothing was written");

        // The home the run uses must not be the account's own: with it, the scratch preferences
        // would sit beside the user's real profile files, and an empty scratch file would say a
        // real default profile is not the default. A read-only command, so that a regression
        // cannot write there.
        if let Some(own) = kr_ipc::paths::passwd_entry().and_then(|entry| entry.home) {
            let own = PathBuf::from(own);
            let scratch = own.join("kr-terminal-profile-test-never-made");
            let (output, said) = run_with(
                &person,
                &["status"],
                &[
                    ("HOME", own.as_os_str()),
                    ("USERPROFILE", own.as_os_str()),
                    (variable, scratch.as_os_str()),
                ],
            );
            assert_eq!(output.status.code(), Some(2), "{said}");
            assert!(said.contains("account's own"), "{said}");
            assert!(!scratch.exists());
        }

        // The profile is installed by a run that is not confined to anything else (the variable names
        // the person's own directory, as every case here does), then a run confined to another home
        // finds a record that names this one.
        let (output, said) = run(&person, &["install", id]);
        assert!(output.status.success(), "{said}");
        let profile = (application.profile)(&person);
        assert!(profile.is_file());
        let installed = person.everything();

        let other = Person::with(&application);
        (application.seed)(&other);
        let domains = other.home.join("domains");
        for arguments in [&["remove", id][..], &["install", id][..]] {
            let (output, said) = run_with(
                &person,
                arguments,
                &[
                    ("HOME", other.home.as_os_str()),
                    ("USERPROFILE", other.home.as_os_str()),
                    ("LOCALAPPDATA", other.home.join("AppData/Local").as_os_str()),
                    ("PATH", other.programs.as_os_str()),
                    (variable, domains.as_os_str()),
                ],
            );
            assert_eq!(output.status.code(), Some(2), "{arguments:?}: {said}");
            assert!(said.contains("confined"), "{said}");
        }
        assert!(profile.is_file(), "the profile the record names is left");
        assert_eq!(person.everything(), installed, "and so is the record");

        // A new install is refused where it would write outside the home too, so that a profile is
        // never written that a confined removal then refuses: Konsole follows XDG_DATA_HOME.
        if application.terminal == ProfileTerminal::Konsole {
            let (output, said) = run(&person, &["remove", id]);
            assert!(output.status.success(), "{said}");
            let elsewhere = person.tree.root().join("elsewhere");
            let (output, said) = run_with(
                &person,
                &["install", id],
                &[("XDG_DATA_HOME", elsewhere.as_os_str())],
            );
            assert_eq!(output.status.code(), Some(2), "{said}");
            assert!(!elsewhere.exists(), "nothing was written outside the home");
        }
    }

    /// KR-REQ-01.21, KR-REQ-26.04: a release build of `kr` does not read the preferences variable.
    /// The `kr` of this suite is a test build, which reads it (kr-cli's development dependency
    /// enables the `testing` feature of the library for it); a value that build refuses is no value
    /// to a release build, which answers as it does without the variable. The release build is made
    /// by the list that runs this (`cargo build --release -p kr-cli --bin kr`) and named in
    /// `KR_RELEASE_PROGRAM`; where that is not set the case returns at once (the harness reports
    /// it as passed), and it fails where `KR_REQUIRE_RELEASE_PROGRAM` is set. Linux only, since a
    /// release build that did read the variable is shown by any platform, and on macOS one that
    /// did not would read the runner's own preferences.
    #[test]
    fn a_release_build_does_not_read_the_preferences_variable() {
        let Some(release) = std::env::var_os("KR_RELEASE_PROGRAM").map(PathBuf::from) else {
            assert!(
                std::env::var_os("KR_REQUIRE_RELEASE_PROGRAM").is_none(),
                "KR_REQUIRE_RELEASE_PROGRAM is set, and KR_RELEASE_PROGRAM names no release build of kr"
            );
            eprintln!("skipped: KR_RELEASE_PROGRAM names no release build of kr");
            return;
        };
        if !cfg!(target_os = "linux") {
            return;
        }
        assert!(release.is_file(), "{} is built", release.display());
        let Some(application) = application() else {
            return;
        };
        let person = Person::with(&application);
        (application.seed)(&person);
        let before = person.everything();

        let (output, said) = run_program(&release, &person, &["status", "--json"], None, &[]);
        assert!(output.status.success(), "{said}");
        let without = document(&output);

        let outside = person.tree.root().join("outside");
        for bad in [
            std::ffi::OsString::new(),
            "relative/domains".into(),
            outside.into_os_string(),
        ] {
            // The test build refuses the value: it is the variable that is being read.
            let (refused, said) =
                run_program(&support::kr(), &person, &["status"], Some(&bad), &[]);
            assert_eq!(refused.status.code(), Some(2), "{bad:?}: {said}");
            // The release build does not look.
            let (output, said) =
                run_program(&release, &person, &["status", "--json"], Some(&bad), &[]);
            assert!(output.status.success(), "{bad:?}: {said}");
            assert_eq!(document(&output), without, "{bad:?}");
        }
        assert_eq!(person.everything(), before, "and nothing was written");
    }

    /// KR-REQ-01.21, KR-REQ-26.04: the command installs the profile and writes nothing else of its
    /// own: no shell startup file, no record of startup entries, no service definition. Status
    /// reads it, a dry run writes nothing, and the removal puts the home back.
    ///
    /// KR-REQ-01.21, KR-REQ-07.42: the start a window needs is what starts the host at sign-in or at
    /// boot (the login item, or the boot start), never the choice of `kr host startup`: a `service`
    /// start runs only when a command asks. A `service` start chosen by hand, with no login item and
    /// no boot start, is no start at sign-in: `status` says so in both forms, and an install makes
    /// no default on the first gate, so a window opened after sign-in is never left a plain shell
    /// by a default that was made on the choice.
    ///
    /// Fails when the choice alone reads as a start at sign-in: `sign_in_start` is not null, or the
    /// install passes the first gate.
    #[cfg(unix)]
    #[test]
    fn a_service_start_chosen_by_hand_with_no_login_item_or_boot_start_is_no_start_at_sign_in() {
        let Some(application) = application() else {
            return;
        };
        if application.terminal == ProfileTerminal::WindowsTerminal {
            return;
        }
        let id = application.terminal.id();
        let person = Person::with(&application);
        (application.seed)(&person);
        kr_ipc::paths::write_owner_only_file(
            &kr_cli::doctor::configuration::document_path(&person.tree.environment()),
            br#"{"version": 1, "revision": 1, "startup": {"controller": "service"}}"#,
        )
        .expect("writes the configuration document");

        let (output, said) = run(&person, &["status", "--json"]);
        assert!(output.status.success(), "{said}");
        let status = document(&output);
        assert_eq!(
            status["readiness"]["sign_in_start"],
            serde_json::Value::Null,
            "a service start nobody has started at sign-in: {status}"
        );
        assert!(
            status["readiness"].get("daemon_start").is_none(),
            "the choice is not a member of the readiness any more: {status}"
        );
        let (output, said) = run(&person, &["status"]);
        assert!(output.status.success(), "{said}");
        assert!(
            said.contains("the host's start at sign-in or at boot: none"),
            "{said}"
        );

        let (output, said) = run(&person, &["install", id, "--json"]);
        assert!(output.status.success(), "{said}");
        let installed = document(&output);
        assert_eq!(installed["default"], false, "{installed}");
        assert_eq!(installed["no_default"], "sign_in_start", "{installed}");

        // The profile is written and no default is made: `status` says why now, in both forms, as
        // the install did.
        let (output, said) = run(&person, &["status", "--json"]);
        assert!(output.status.success(), "{said}");
        assert_eq!(
            listed(&document(&output), id)["no_default"],
            "sign_in_start"
        );
        let (output, said) = run(&person, &["status"]);
        assert!(output.status.success(), "{said}");
        assert!(
            said.contains("not the default: the host does not start at sign-in"),
            "{said}"
        );
    }

    /// KR-REQ-07.42, the part about no shell-wide replacement: the command installs the profile and
    /// writes nothing else of its own, no shell startup file, no record of startup entries and no
    /// service definition, and the removal puts the home back. Not shown here: a window of the
    /// profile starting a session.
    #[test]
    fn the_command_installs_reads_and_removes_the_profile_alone() {
        let Some(application) = application() else {
            return;
        };
        let id = application.terminal.id();
        let person = Person::with(&application);
        (application.seed)(&person);
        let before = person.everything();

        let (output, said) = run(&person, &["status", "--json"]);
        assert!(output.status.success(), "{said}");
        let status = document(&output);
        assert_eq!(listed(&status, id)["installed"], true);
        assert_eq!(listed(&status, id)["profile"], "none");
        assert_eq!(
            listed(&status, id)["no_default"],
            serde_json::Value::Null,
            "no profile is recorded, so no default is wanted"
        );
        assert_eq!(person.everything(), before, "status writes nothing");

        let (output, said) = run(&person, &["install", id, "--dry-run", "--json"]);
        assert!(output.status.success(), "{said}");
        assert_eq!(document(&output)["dry_run"], true);
        assert_eq!(person.everything(), before, "a dry run writes nothing");

        let (output, said) = run(&person, &["install", id, "--json"]);
        assert!(output.status.success(), "{said}");
        let installed = document(&output);
        assert_eq!(installed["terminal"], id);
        // No default is made here: the host of this environment does not start at sign-in, which is
        // the first gate (Windows Terminal gets no default at all), and no trial session is made.
        assert_eq!(installed["default"], false);
        assert_eq!(installed["pending"], false);
        assert_eq!(
            installed["no_default"],
            if application.terminal == ProfileTerminal::WindowsTerminal {
                "not_written"
            } else {
                "sign_in_start"
            }
        );
        assert_eq!(installed["command"][1], "new");
        assert_eq!(installed["command"][2], "--attach");
        assert_eq!(
            installed["command"][3],
            if application.terminal == ProfileTerminal::WindowsTerminal {
                "--hold-on-failure"
            } else {
                "--or-shell"
            }
        );
        let file = (application.profile)(&person);
        assert!(file.is_file());
        let after = person.everything();
        let added: Vec<String> = after
            .keys()
            .filter(|path| !before.contains_key(*path))
            .map(|path| path.display().to_string())
            .collect();
        let state = person.tree.paths().state_root();
        assert!(
            added.iter().all(|path| {
                path.ends_with(PROFILE_RECORD_NAME)
                    || path.ends_with(&format!(".{PROFILE_RECORD_NAME}.kalareach-lock"))
                    || file.strip_prefix(&person.home).is_ok_and(|profile| {
                        Path::new(path).starts_with(profile) || profile.starts_with(path)
                    })
            }),
            "an install adds the profile, its record and the record's lock: {added:?} (state {})",
            state.display()
        );
        assert!(
            !after.keys().any(|path| {
                let path = path.display().to_string();
                path.contains("shell-entries")
                    || path.contains(".zshrc")
                    || path.contains(".bashrc")
            }),
            "and no shell startup entry or its record"
        );
        for (path, contents) in &before {
            assert_eq!(
                after.get(path),
                Some(contents),
                "{} is as it was",
                path.display()
            );
        }

        let (output, said) = run(&person, &["status", "--json"]);
        assert!(output.status.success(), "{said}");
        let status = document(&output);
        assert_eq!(listed(&status, id)["profile"], "matches");
        // The two members setup reads: nothing waits and no default was made.
        assert_eq!(listed(&status, id)["pending"], serde_json::Value::Null);
        assert_eq!(listed(&status, id)["default_made"], false);
        assert_eq!(
            listed(&status, id)["no_default"],
            installed["no_default"],
            "status gives the reason the install gave"
        );
        assert_eq!(
            listed(&status, id)["undo"],
            serde_json::json!([]),
            "no default was made, so no command puts one back"
        );

        let (output, said) = run(&person, &["remove", "--json"]);
        assert!(output.status.success(), "{said}");
        assert_eq!(document(&output)["profiles"][0]["result"], "removed");
        assert!(
            document(&output)["profiles"][0].get("defaults").is_none(),
            "no key was put back, so no `defaults` member"
        );
        assert!(!file.exists());
        assert!(person.record().profiles().expect("reads").is_empty());
        let mut seeded_again = BTreeMap::new();
        collect(&person.home, &person.home, &mut seeded_again);
        for (path, contents) in before.iter().filter(|(path, _)| !path.starts_with("state")) {
            if let Some(found) = seeded_again.get(path) {
                assert_eq!(found, contents, "{} is as it was", path.display());
            }
        }
    }

    /// KR-REQ-01.21: a refusal that sends a person to another terminal says the one way to a plain
    /// terminal, in the same words each time. With no profile written it is the general words
    /// alone; once the profile is written it names where the application opens a window of another
    /// profile, then ends in the general words; after the removal it is the general words again.
    /// A refusal that cannot establish whether the process is inside a session does not carry it.
    ///
    /// Fails today: the refusal names a window "not opened through the KalaReach profile", which is
    /// no way out for a person whose window is of another profile.
    #[test]
    fn a_refusal_inside_a_session_names_the_way_to_a_plain_terminal() {
        let Some(application) = application() else {
            return;
        };
        let id = application.terminal.id();
        let person = Person::with(&application);
        (application.seed)(&person);
        let stop = || -> String {
            let output = std::process::Command::new(support::kr())
                .args(["--json", "host", "stop"])
                .env_clear()
                .env("PATH", &person.programs)
                .env("HOME", &person.home)
                .env("USERPROFILE", &person.home)
                .env("KR_RUNTIME_DIR", person.tree.paths().runtime_root())
                .env("KR_STATE_DIR", person.tree.paths().state_root())
                .env("KR_SESSION", "x")
                .current_dir(&person.home)
                .stdin(std::process::Stdio::null())
                .output()
                .expect("kr runs");
            assert_eq!(output.status.code(), Some(8), "{output:?}");
            let refused = document(&output);
            assert_eq!(refused["code"], "PERMISSION_DENIED", "{refused}");
            refused["message"].as_str().expect("a message").to_owned()
        };
        let general = "that is not a KalaReach session, such as an SSH login.";
        let plain = "Run it in a terminal of this account that is not a KalaReach session, such as an SSH login.";

        let before = stop();
        assert!(before.contains(plain), "{before}");
        assert!(!before.contains("opened through"), "{before}");

        let (output, said) = run(&person, &["install", id, "--json"]);
        assert!(output.status.success(), "{said}");
        let named = stop();
        assert!(
            named.contains("Run it in a window of a profile other than KalaReach ("),
            "{named}"
        );
        assert!(named.contains(application.terminal.name()), "{named}");
        assert!(named.contains(general), "{named}");
        assert!(!named.contains("opened through"), "{named}");

        let (output, said) = run(&person, &["remove", "--json"]);
        assert!(output.status.success(), "{said}");
        assert!(stop().contains(plain));
    }

    /// KR-REQ-01.21: an application that is not installed is refused with a message, an
    /// application of another platform is refused as a usage mistake, and neither writes anything.
    #[test]
    fn the_command_refuses_what_is_not_installed_and_what_is_not_on_this_platform() {
        let Some(id) = this_platform() else {
            return;
        };
        let person = Person::new();
        // The command looks for an application in the system's own folders too, which a test cannot
        // empty: where this machine has the application, there is nothing to refuse.
        let mut theirs = ProfileHome::of_this_user().expect("a home");
        theirs.programs = vec![person.programs.clone()];
        // Only the applications are the machine's own: its preferences are not asked.
        theirs.iterm_preferences = person.places().iterm_preferences;
        theirs.terminal_preferences = person.places().terminal_preferences;
        theirs
            .applications
            .retain(|folder| !folder.starts_with(&theirs.home));
        let terminal = ProfileTerminal::from_id(id).expect("a known application");
        if profile::is_present(terminal, &theirs) {
            eprintln!("skipped: {id} is installed on this machine, and the command would find it");
            return;
        }
        let before = person.everything();
        let (output, said) = run(&person, &["install", id]);
        assert_eq!(output.status.code(), Some(7), "{said}");
        assert!(said.contains("is not installed"), "{said}");
        let elsewhere = ProfileTerminal::ALL
            .iter()
            .find(|terminal| !ProfileTerminal::on_this_platform().contains(terminal))
            .expect("some application is of another platform");
        let (output, said) = run(&person, &["install", elsewhere.id()]);
        assert_eq!(output.status.code(), Some(2), "{said}");
        let (output, said) = run(&person, &["install", "xterm"]);
        assert_eq!(output.status.code(), Some(2), "{said}");
        assert_eq!(person.everything(), before, "nothing was written");
    }

    /// KR-REQ-01.21: an edited profile is left by `remove`, which says so and exits as a success,
    /// and a profile by hand at the place is refused by `install`.
    #[test]
    fn the_command_leaves_what_the_person_changed_and_refuses_what_is_not_kr_s() {
        let Some(application) = application() else {
            return;
        };
        let id = application.terminal.id();
        let person = Person::with(&application);
        let file = (application.profile)(&person);
        std::fs::create_dir_all(file.parent().expect("a directory")).expect("a directory");
        std::fs::write(&file, "by hand").expect("by hand");
        let (output, said) = run(&person, &["install", id]);
        assert_eq!(output.status.code(), Some(2), "{said}");
        assert!(said.contains("kr did not write it"), "{said}");
        std::fs::remove_file(&file).expect("removed");

        let (output, said) = run(&person, &["install", id]);
        assert!(output.status.success(), "{said}");
        std::fs::write(&file, "edited").expect("edited");
        let (output, said) = run(&person, &["remove"]);
        assert!(output.status.success(), "{said}");
        assert!(said.contains("no longer kr's to remove"), "{said}");
        assert!(file.is_file(), "the edited file is left");
    }

    /// KR-REQ-26.04: a removal that cannot take a profile out says so once. With `--json` the
    /// output is one document and the failure is the exit status; the record keeps the entry, and
    /// the next removal finishes the job.
    #[cfg(unix)]
    #[test]
    fn a_removal_that_fails_prints_one_document_and_keeps_the_record() {
        use std::os::unix::fs::PermissionsExt as _;

        /// Gives a directory its mode back when it goes, so the test's own tree can be removed.
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let Some(application) = application() else {
            return;
        };
        if rustix::process::getuid().is_root() {
            // A directory without write permission stops nobody who is root.
            return;
        }
        let id = application.terminal.id();
        let person = Person::with(&application);
        (application.seed)(&person);
        let (output, said) = run(&person, &["install", id, "--json"]);
        assert!(output.status.success(), "{said}");

        // The folder a removal moves the file aside into cannot be written to.
        let file = (application.profile)(&person);
        let staging = file
            .parent()
            .and_then(Path::parent)
            .expect("the folder above the watched one")
            .to_path_buf();
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o555))
            .expect("read-only");
        let restore = Restore(staging);
        let (output, said) = run(&person, &["remove", "--json"]);
        assert_eq!(output.status.code(), Some(1), "{said}");
        let one: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("one document: {error}: {said}"));
        assert_eq!(one["ok"], false);
        assert_eq!(one["profiles"][0]["result"], "failed");
        assert!(
            output.stderr.is_empty(),
            "nothing more is said: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(file.is_file(), "the profile is left");
        assert_eq!(person.record().profiles().expect("reads").len(), 1);

        drop(restore);
        let (output, said) = run(&person, &["remove", "--json"]);
        assert!(output.status.success(), "{said}");
        assert_eq!(document(&output)["profiles"][0]["result"], "removed");
        assert!(!file.exists());
    }
}

/// KR-REQ-01.21: the command that Terminal's entry holds is read by the person's login shell, and
/// the shell can be any of those a person uses, so each one reads it as the program's own path whole
/// and the arguments, and the program replaces the shell: a space, a quote of either kind, a `$`, a
/// backslash alone, doubled and before a quote, and a `!`. Every installed shell of
/// `login_shells` reads it, fish and csh among them; where there is no fish the run says so, and
/// that run does not show fish's own parser. The shells run with `-c`, not as a login shell or at a
/// prompt: the interactive start-up and the prompt are what the hosted run of Terminal shows.
#[cfg(unix)]
#[test]
fn the_command_of_terminals_entry_reads_back_whole_in_every_login_shell() {
    say_when_fish_is_missing();
    let person = Person::new();
    for directory in LOGIN_SHELL_DIRECTORIES {
        let command = hard_command(person.tree.root(), directory);
        let text = kr_shell_integration::host::terminal_profile::words::exec_words(&command);
        // What follows the command runs only if the command did not replace the shell, and shows as
        // a word of its own.
        for (shell, words) in read_by_login_shells(&format!("{text}; printf after"), &person.home) {
            assert_eq!(words, command, "{directory}: {shell} reads {text}");
        }
    }
}

/// Terminal.app, whose profile is an entry of its preferences' dictionary of profiles. These run
/// on macOS, where `defaults` and `plutil` are, and only ever against a preferences file of the
/// test's own, named by its path: the person's own preferences are not reachable from them.
#[cfg(target_os = "macos")]
mod terminal_app {
    use super::*;

    /// The preferences of a person who has Terminal's two usual profiles and chose `Pro`, whose font
    /// and colours are data, as Terminal keeps them: JSON cannot hold those.
    const PREFERENCES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Default Window Settings</key><string>Pro</string>
  <key>Startup Window Settings</key><string>Pro</string>
  <key>Window Settings</key>
  <dict>
    <key>Basic</key><dict><key>name</key><string>Basic</string><key>type</key><string>Window Settings</string><key>ProfileCurrentVersion</key><real>2.07</real></dict>
    <key>Pro</key><dict><key>name</key><string>Pro</string><key>type</key><string>Window Settings</string><key>ProfileCurrentVersion</key><real>2.07</real><key>BackgroundBlur</key><real>0.5</real><key>Font</key><data>YnBsaXN0MDDUAQIDBAUGBwpYJHZlcnNpb25ZJGFyY2hpdmVyVCR0b3BYJG9iamVjdHM=</data><key>BackgroundColor</key><data>AAECAwQF</data><key>when</key><date>2026-01-01T00:00:00Z</date></dict>
  </dict>
</dict>
</plist>
"#;

    /// A person who has Terminal and preferences of their own.
    fn person() -> (Person, PathBuf) {
        with_terminal(Person::new())
    }

    /// [`person`] for a case that starts a program under Terminal's name.
    fn person_alone() -> (Person, PathBuf) {
        with_terminal(Person::alone())
    }

    fn with_terminal(person: Person) -> (Person, PathBuf) {
        std::fs::create_dir_all(person.home.join("Applications/Terminal.app"))
            .expect("the application");
        let domain = person.home.join("domains/com.apple.Terminal");
        std::fs::create_dir_all(domain.parent().expect("a directory")).expect("a directory");
        std::fs::write(plist(&domain), PREFERENCES).expect("preferences");
        (person, domain)
    }

    /// The preferences file the domain names: `defaults` appends `.plist` to the path it is given,
    /// after any extension the name has (`com.apple.Terminal` has one that is not a file type).
    fn plist(domain: &Path) -> PathBuf {
        let mut path = domain.as_os_str().to_owned();
        path.push(".plist");
        PathBuf::from(path)
    }

    /// The value at a key path of the preferences file, in the format `plutil` writes with its keys
    /// in order and holds every type, or `None` where there is none.
    fn xml(domain: &Path, key_path: &str) -> Option<String> {
        let output = std::process::Command::new("/usr/bin/plutil")
            .args(["-extract", key_path, "xml1", "-o", "-"])
            .arg(plist(domain))
            .output()
            .expect("plutil runs");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The value at a key path as `plutil` prints it raw (a string as it is, data in base 64).
    fn raw(domain: &Path, key_path: &str) -> String {
        let output = std::process::Command::new("/usr/bin/plutil")
            .args(["-extract", key_path, "raw", "-o", "-"])
            .arg(plist(domain))
            .output()
            .expect("plutil runs");
        assert!(output.status.success(), "{key_path}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// The whole preferences file in the format `plutil` writes, without the entry kr writes.
    fn without_the_entry(domain: &Path) -> String {
        let converted = std::process::Command::new("/usr/bin/plutil")
            .args(["-convert", "xml1", "-o", "-"])
            .arg(plist(domain))
            .output()
            .expect("plutil runs");
        assert!(converted.status.success());
        let mut removing = std::process::Command::new("/usr/bin/plutil")
            .args(["-remove", "Window Settings.KalaReach", "-o", "-", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("plutil runs");
        use std::io::Write as _;
        let _ = removing
            .stdin
            .take()
            .expect("a pipe")
            .write_all(&converted.stdout);
        let removed = removing.wait_with_output().expect("plutil ends");
        // Where there is no entry to remove, the file is what it is.
        String::from_utf8_lossy(if removed.status.success() {
            &removed.stdout
        } else {
            &converted.stdout
        })
        .into_owned()
    }

    /// Edits the preferences file as the person would, with `plutil`.
    fn edit(domain: &Path, arguments: &[&str]) {
        let status = std::process::Command::new("/usr/bin/plutil")
            .args(arguments)
            .arg(plist(domain))
            .status()
            .expect("plutil runs");
        assert!(status.success(), "{arguments:?}");
    }

    /// KR-REQ-01.21: an install adds one entry to the dictionary of profiles, a copy of the profile
    /// the person opens windows with (its font and colours too, which are data) and with a command
    /// of its own; nothing else in the preferences moves; a removal puts the preferences back as
    /// they were.
    #[test]
    fn an_install_adds_one_entry_copied_from_the_default_profile_and_a_removal_takes_it_out() {
        let (person, domain) = person();
        let before = without_the_entry(&domain);
        let command = command_in(person.tree.root());
        person
            .install(ProfileTerminal::AppleTerminal, &command)
            .expect("installs");

        assert_eq!(raw(&domain, "Window Settings.KalaReach.name"), "KalaReach");
        for copied in ["BackgroundBlur", "Font", "BackgroundColor"] {
            assert_eq!(
                raw(&domain, &format!("Window Settings.KalaReach.{copied}")),
                raw(&domain, &format!("Window Settings.Pro.{copied}")),
                "{copied} is copied from the person's default profile as it is"
            );
        }
        let command_string = raw(&domain, "Window Settings.KalaReach.CommandString");
        assert!(
            command_string.ends_with("kr dir/kr' new --attach --or-shell"),
            "the command is quoted for the shell that runs it: {command_string}"
        );
        assert_eq!(
            without_the_entry(&domain),
            before,
            "nothing else in the preferences moved"
        );

        assert_eq!(
            person
                .remove(ProfileTerminal::AppleTerminal)
                .expect("removes"),
            Removed::Removed
        );
        assert_eq!(without_the_entry(&domain), before);
        assert!(xml(&domain, "Window Settings.KalaReach").is_none());
        assert!(person.record().profiles().expect("reads").is_empty());
    }

    /// KR-REQ-01.21: an install that waits for Terminal, over the entry an earlier release wrote
    /// (the same profile with another command), leaves that entry as it stands while it waits and the
    /// record still names it; the apply that follows writes the new text over it, the entry then
    /// matches the record's text alone, and a removal takes it out. Without that the entry would
    /// read as changed for ever: the apply would write nothing, an install again would refuse it as a
    /// profile kr did not write, and a removal would leave it and forget it.
    ///
    /// Fails when the apply leaves the earlier entry in place, or the record stops matching it.
    #[test]
    fn an_install_that_waits_over_an_entry_that_stands_is_written_over_it_by_the_apply() {
        use kr_shell_integration::host::terminal_profile::defaults::{Outside, ShellEntry, Trial};
        use kr_shell_integration::host::terminal_profile::record::Pending;
        use kr_shell_integration::host::terminal_profile::{Applied, Standing};

        let (person, domain) = person();
        let terminal = ProfileTerminal::AppleTerminal;
        let mut earlier = command_in(person.tree.root());
        earlier.pop();
        earlier.push("--hold-on-failure".to_owned());
        person.install(terminal, &earlier).expect("installs");
        let command_before = raw(&domain, "Window Settings.KalaReach.CommandString");
        assert!(
            command_before.ends_with("--hold-on-failure"),
            "{command_before}"
        );

        let places = person.places();
        let standing_of = |recorded| profile::status(terminal, &places, Some(recorded)).standing;
        {
            let writers = kr_cli::barrier::hold(person.tree.paths()).expect("the writers' lock");
            let permit = kr_cli::barrier::permit(&writers, &PROFILE_WRITTEN).expect("a permit");
            let record = person.record();
            let held = record.hold(&permit).expect("holds the record");
            let recorded = held.profile(terminal).expect("reads");
            let plan = profile::plan(
                terminal,
                &places,
                &command_in(person.tree.root()),
                recorded.as_ref(),
            )
            .expect("plans");
            profile::install_waiting(&held, &plan).expect("records the install that waits");

            assert_eq!(
                raw(&domain, "Window Settings.KalaReach.CommandString"),
                command_before,
                "nothing is written while the install waits"
            );
            let waiting = held.profile(terminal).expect("reads").expect("a profile");
            assert_eq!(waiting.pending, Some(Pending::Install));
            assert_eq!(
                standing_of(waiting),
                Some(Standing::Matches),
                "the record still names the entry that stands"
            );

            let outside = Outside {
                starts_at_sign_in: false,
                shell_entry: ShellEntry::NotInPlace,
                roots_from_environment: false,
                trial: Trial::NotRun,
            };
            let applied = profile::apply(&held, terminal, &places, &outside).expect("applies");
            assert!(matches!(applied, Applied::Installed(_)), "{applied:?}");
            let command_now = raw(&domain, "Window Settings.KalaReach.CommandString");
            assert!(
                command_now.ends_with("--or-shell") && !command_now.contains("--hold-on-failure"),
                "the new text was written over the earlier entry: {command_now}"
            );
            let applied_to = held.profile(terminal).expect("reads").expect("a profile");
            assert_eq!(applied_to.pending, None);
            assert_eq!(
                standing_of(applied_to),
                Some(Standing::Matches),
                "the record matches the entry that was written"
            );
        }
        assert_eq!(
            person.remove(terminal).expect("removes"),
            Removed::Removed,
            "the entry is the record's, so a removal takes it out"
        );
        assert!(xml(&domain, "Window Settings.KalaReach").is_none());
    }

    /// KR-REQ-01.21: what Terminal starts for the entry's command is the program's own path whole
    /// and the arguments, whatever the store's path holds (a space, as the macOS store's does, a
    /// quote, a `$`, a backslash, a `!`), and the program replaces the shell. Terminal's rule for
    /// the entry: with `RunCommandAsShell` true ("Run inside shell" off) the command replaces the
    /// shell and is split at white space, with no quote read; with it false the person's login
    /// shell reads the command, by its own rule, so each installed login shell reads it here.
    #[test]
    fn the_command_starts_the_program_whole_from_a_path_with_a_space_or_a_quote_and_replaces_the_shell()
     {
        say_when_fish_is_missing();
        for directory in LOGIN_SHELL_DIRECTORIES {
            let (person, domain) = person();
            let command = hard_command(person.tree.root(), directory);
            person
                .install(ProfileTerminal::AppleTerminal, &command)
                .expect("installs");
            let text = raw(&domain, "Window Settings.KalaReach.CommandString");
            if raw(&domain, "Window Settings.KalaReach.RunCommandAsShell") == "true" {
                let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
                assert_eq!(
                    words, command,
                    "{directory}: Terminal splits at white space"
                );
                continue;
            }
            // What follows the command runs only if the command did not replace the shell, and shows
            // as a word of its own.
            for (shell, words) in
                read_by_login_shells(&format!("{text}; printf after"), &person.home)
            {
                assert_eq!(words, command, "{directory}: {shell} reads {text}");
            }
        }
    }

    /// An entry that holds data is read whole: one the person changes by a font or a colour is a
    /// changed entry, left by a removal and named, and not one that is gone; and one of the
    /// profiles' name that holds data and that kr did not write is refused and left as it is.
    #[test]
    fn an_entry_that_holds_data_is_changed_when_its_data_is_and_foreign_when_kr_did_not_write_it() {
        let (person, domain) = person();
        let command = command_in(person.tree.root());
        person
            .install(ProfileTerminal::AppleTerminal, &command)
            .expect("installs");
        edit(
            &domain,
            &[
                "-replace",
                "Window Settings.KalaReach.BackgroundColor",
                "-data",
                "AAEC",
            ],
        );
        let recorded = person
            .record()
            .profiles()
            .expect("reads")
            .into_iter()
            .find(|profile| profile.terminal == ProfileTerminal::AppleTerminal);
        let status = profile::status(ProfileTerminal::AppleTerminal, &person.places(), recorded);
        assert_eq!(status.standing, Some(profile::Standing::Changed));
        let removed = person
            .remove(ProfileTerminal::AppleTerminal)
            .expect("removes");
        assert!(matches!(removed, Removed::Changed { .. }), "{removed:?}");
        assert_eq!(
            raw(&domain, "Window Settings.KalaReach.BackgroundColor"),
            "AAEC"
        );
        edit(&domain, &["-remove", "Window Settings.KalaReach"]);

        let by_hand = r#"<dict><key>name</key><string>KalaReach</string><key>Font</key><data>AAEC</data></dict>"#;
        edit(
            &domain,
            &["-insert", "Window Settings.KalaReach", "-xml", by_hand],
        );
        let entry_before = xml(&domain, "Window Settings.KalaReach");
        let refused = person.install(ProfileTerminal::AppleTerminal, &command);
        assert!(
            matches!(refused, Err(ProfileError::ForeignProfile(_))),
            "{refused:?}"
        );
        assert_eq!(xml(&domain, "Window Settings.KalaReach"), entry_before);
        assert!(person.record().profiles().expect("reads").is_empty());
    }

    /// An entry of the profiles' name that kr did not write is refused and left; one the person
    /// changed is left and forgotten; one that is gone is forgotten; the default is left.
    #[test]
    fn a_foreign_entry_is_refused_and_a_changed_one_is_left_and_a_default_one_is_kept() {
        let (person, domain) = person();
        let command = command_in(person.tree.root());

        edit(
            &domain,
            &[
                "-insert",
                "Window Settings.KalaReach",
                "-dictionary",
                "-o",
                &plist(&domain).display().to_string(),
            ],
        );
        let refused = person.install(ProfileTerminal::AppleTerminal, &command);
        assert!(
            matches!(refused, Err(ProfileError::ForeignProfile(_))),
            "{refused:?}"
        );
        assert!(person.record().profiles().expect("reads").is_empty());
        edit(&domain, &["-remove", "Window Settings.KalaReach"]);

        person
            .install(ProfileTerminal::AppleTerminal, &command)
            .expect("installs");
        // The default: the person chooses it.
        edit(
            &domain,
            &[
                "-replace",
                "Default Window Settings",
                "-string",
                "KalaReach",
            ],
        );
        assert_eq!(
            person
                .remove(ProfileTerminal::AppleTerminal)
                .expect("removes"),
            Removed::Default
        );
        assert!(xml(&domain, "Window Settings.KalaReach").is_some());
        assert_eq!(
            person.record().profiles().expect("reads").len(),
            1,
            "the entry stays"
        );
        edit(
            &domain,
            &["-replace", "Default Window Settings", "-string", "Pro"],
        );

        // A change.
        edit(
            &domain,
            &[
                "-replace",
                "Window Settings.KalaReach.name",
                "-string",
                "Mine now",
            ],
        );
        let removed = person
            .remove(ProfileTerminal::AppleTerminal)
            .expect("removes");
        assert!(matches!(removed, Removed::Changed { .. }), "{removed:?}");
        assert!(xml(&domain, "Window Settings.KalaReach").is_some());
        assert!(person.record().profiles().expect("reads").is_empty());
        edit(&domain, &["-remove", "Window Settings.KalaReach"]);

        // Gone.
        person
            .install(ProfileTerminal::AppleTerminal, &command)
            .expect("installs");
        edit(&domain, &["-remove", "Window Settings.KalaReach"]);
        assert_eq!(
            person
                .remove(ProfileTerminal::AppleTerminal)
                .expect("removes"),
            Removed::AlreadyGone
        );
    }

    /// Preferences with no dictionary of profiles are refused and left, so that the one entry kr
    /// writes is not the only profile Terminal has.
    #[test]
    fn preferences_with_no_profiles_are_refused_with_nothing_written() {
        let (person, domain) = person();
        edit(&domain, &["-remove", "Window Settings"]);
        let before = std::fs::read(plist(&domain)).expect("preferences");
        let refused = person.install(
            ProfileTerminal::AppleTerminal,
            &command_in(person.tree.root()),
        );
        assert!(
            matches!(refused, Err(ProfileError::NoProfiles(_))),
            "{refused:?}"
        );
        assert_eq!(std::fs::read(plist(&domain)).expect("preferences"), before);
    }

    /// An entry of the profiles' name that appears between the plan of an install and its write is
    /// not written over: the write checks again on what is there then, and the person's entry is
    /// as they left it.
    #[test]
    fn an_entry_that_appears_between_the_plan_and_the_write_is_not_overwritten() {
        let (person, domain) = person();
        let command = command_in(person.tree.root());
        let writers = kr_cli::barrier::hold(person.tree.paths()).expect("the writers' lock");
        let permit = kr_cli::barrier::permit(&writers, &PROFILE_WRITTEN).expect("a permit");
        let record = person.record();
        let held = record.hold(&permit).expect("holds the record");
        let plan = profile::plan(
            ProfileTerminal::AppleTerminal,
            &person.places(),
            &command,
            None,
        )
        .expect("a plan");
        let by_hand = r#"<dict><key>name</key><string>KalaReach</string><key>Font</key><data>AAEC</data></dict>"#;
        edit(
            &domain,
            &["-insert", "Window Settings.KalaReach", "-xml", by_hand],
        );
        let entry_before = xml(&domain, "Window Settings.KalaReach");

        let written = profile::install(&held, &plan);
        assert!(
            matches!(written, Err(ProfileError::ForeignProfile(_))),
            "{written:?}"
        );
        assert_eq!(xml(&domain, "Window Settings.KalaReach"), entry_before);
        drop(held);
        assert!(person.record().profiles().expect("reads").is_empty());
    }

    /// Preferences that cannot be written are left as they are, and so is the record: an install
    /// that could not write records nothing, and a removal that could not write keeps its entry,
    /// and the next one finishes once the preferences can be written.
    #[test]
    fn preferences_that_cannot_be_written_are_left_and_so_is_the_record() {
        use std::os::unix::fs::PermissionsExt as _;

        /// Gives a directory its mode back when it goes, so the test's own tree can be removed.
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let (person, domain) = person();
        if rustix::process::getuid().is_root() {
            return;
        }
        let command = command_in(person.tree.root());
        let folder = domain.parent().expect("a directory").to_path_buf();
        let before = std::fs::read(plist(&domain)).expect("preferences");

        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555))
            .expect("read-only");
        let restore = Restore(folder.clone());
        let refused = person.install(ProfileTerminal::AppleTerminal, &command);
        assert!(
            matches!(refused, Err(ProfileError::ToolFailed { .. })),
            "{refused:?}"
        );
        assert!(person.record().profiles().expect("reads").is_empty());
        assert_eq!(std::fs::read(plist(&domain)).expect("preferences"), before);
        drop(restore);

        person
            .install(ProfileTerminal::AppleTerminal, &command)
            .expect("installs");
        let installed = std::fs::read(plist(&domain)).expect("preferences");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555))
            .expect("read-only");
        let restore = Restore(folder);
        let failed = person.remove(ProfileTerminal::AppleTerminal);
        assert!(
            matches!(failed, Err(ProfileError::ToolFailed { .. })),
            "{failed:?}"
        );
        assert_eq!(person.record().profiles().expect("reads").len(), 1);
        assert_eq!(
            std::fs::read(plist(&domain)).expect("preferences"),
            installed
        );
        drop(restore);
        assert_eq!(
            person
                .remove(ProfileTerminal::AppleTerminal)
                .expect("finishes"),
            Removed::Removed
        );
    }

    /// A process called `Terminal`, which is what a Terminal that runs is called: a link to `sleep`
    /// stands in for the application, because the system's own programs do not run as copies and a
    /// process is named for the path it was started by. It is ended when it is dropped, so a case
    /// that fails between its start and its end leaves none running once the table of processes is
    /// let go of.
    struct RunningTerminal(std::process::Child);

    impl RunningTerminal {
        /// Starts the stand-in. Only a case that holds the table alone starts one: the table is the
        /// machine's, and every other case of this test program reads it.
        fn start(person: &Person) -> Self {
            assert!(
                person.is_alone(),
                "a program under a terminal application's name is started by a case that runs alone"
            );
            let stand_in = person.tree.root().join("running").join("Terminal");
            std::fs::create_dir_all(stand_in.parent().expect("a directory")).expect("a directory");
            std::os::unix::fs::symlink("/bin/sleep", &stand_in).expect("a link");
            Self(
                std::process::Command::new(&stand_in)
                    .arg("600")
                    .spawn()
                    .expect("starts"),
            )
        }

        /// The stand-in quits, and is gone from the table of processes when this returns.
        fn quit(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for RunningTerminal {
        fn drop(&mut self) {
            self.quit();
        }
    }

    /// A process called `Terminal` is the person's own Terminal running. A removal then waits for
    /// it: Terminal's preferences are not written, and the record holds the removal as pending, which
    /// `status` shows. With no host to make it when Terminal quits, the command refuses and names
    /// `apply`; once Terminal has quit, `apply` makes the removal. The process table is the
    /// machine's, so the case holds it alone (`support/program_table.rs`): no other case of this
    /// test program finds a Terminal running while this one's stand-in does.
    #[test]
    fn the_command_waits_for_a_running_terminal_and_apply_finishes_the_removal() {
        let (person, domain) = person_alone();
        person
            .install(
                ProfileTerminal::AppleTerminal,
                &command_in(person.tree.root()),
            )
            .expect("installs");
        let mut running = RunningTerminal::start(&person);
        let ready = profile::must_wait(ProfileTerminal::AppleTerminal);
        let kr = |arguments: &[&str]| {
            let output = std::process::Command::new(support::kr())
                .args(["host", "terminal-profile"])
                .args(arguments)
                .env_clear()
                .env("HOME", &person.home)
                .env("PATH", &person.programs)
                .env("KR_RUNTIME_DIR", person.tree.paths().runtime_root())
                .env("KR_STATE_DIR", person.tree.paths().state_root())
                .output()
                .expect("kr runs");
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            (output, said)
        };
        let (waited, waited_said) = kr(&["remove", "apple-terminal"]);
        let (status, status_said) = kr(&["status", "--json"]);
        running.quit();
        assert!(ready, "a process called Terminal is a running Terminal");

        assert!(!waited.status.success(), "{waited_said}");
        assert!(waited_said.contains("is running"), "{waited_said}");
        assert!(
            waited_said.contains("kr host terminal-profile apply"),
            "{waited_said}"
        );
        assert!(
            xml(&domain, "Window Settings.KalaReach").is_some(),
            "Terminal's preferences were not written"
        );
        let recorded = person.record().profiles().expect("reads");
        assert_eq!(recorded.len(), 1, "the entry stays");
        assert_eq!(
            recorded[0].pending,
            Some(kr_shell_integration::host::terminal_profile::record::Pending::Remove)
        );

        assert!(status.status.success(), "{status_said}");
        let status: serde_json::Value = serde_json::from_slice(&status.stdout).expect("a document");
        let terminal = status["terminals"]
            .as_array()
            .expect("a list")
            .iter()
            .find(|terminal| terminal["terminal"] == "apple-terminal")
            .expect("Terminal is listed");
        assert_eq!(terminal["pending"], "remove");
        assert_eq!(terminal["default_made"], false);

        let (applied, applied_said) = kr(&["apply"]);
        assert!(applied.status.success(), "{applied_said}");
        assert!(
            xml(&domain, "Window Settings.KalaReach").is_none(),
            "the entry is taken out once Terminal has quit"
        );
        assert!(person.record().profiles().expect("reads").is_empty());
    }
}
