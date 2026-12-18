//! What the program and its guides tell a person to type: each `kr host` command a text names is
//! one the program has, each command that ends a process by force is the forced one, and each
//! command line of the remove guide is one the command line's parser takes, in the order the guide
//! needs, and the guide gives no line that removes a folder.
//!
//! The scan reads the product's own strings, the `///` lines that become a command's help, and the
//! guides. It does not judge whether a remedy works; a remedy's accuracy is read in review.
//!
//! Its limits: it stops at a source file's test module, whether the module is private (`mod `) or
//! crate-visible and named `tests` (`pub(crate) mod tests`), so a text after that module is not
//! read, and a crate-visible module of any other name does not end the scan; it skips the `tests`
//! folders and every comment that is not help; and it reads every guide under
//! `docs` except the conformance document, which lists the words of a source check and gives no
//! person an instruction. It also misses a command's word that follows a string continuation (a
//! `kr host` at the end of one line of a string and its word at the start of the next), and a plain
//! `kill` with a process number, which is not the forced one and carries no signal for the scan to
//! read.

use std::path::{Path, PathBuf};

use clap::CommandFactory as _;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file under `root` with one of the extensions, skipping build output and dependencies.
fn files(root: &Path, extensions: &[&str], found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        if name == "target" || name == "node_modules" || name.to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            files(&path, extensions, found);
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extensions.contains(&extension))
        {
            found.push(path);
        }
    }
}

/// Whether a source file defines command-line arguments by derive, so that the `///` lines of its
/// items are the help a person reads.
fn makes_help(source: &str) -> bool {
    source.lines().any(|line| {
        line.contains("derive(")
            && ["Parser", "Subcommand", "Args", "ValueEnum"]
                .iter()
                .any(|name| line.contains(name))
    })
}

/// Where a source file's test module begins: a private module, or a crate-visible one named
/// `tests` that other files' cases reach. A crate-visible module of another name holds product
/// text and is no marker.
const TEST_MODULE_MARKERS: [&str; 2] = [
    "\n#[cfg(test)]\nmod ",
    "\n#[cfg(test)]\npub(crate) mod tests {",
];

/// What a source file tells a person: its strings, and its `///` lines where they become help.
/// The file's test module is left out, since a test runs processes of its own (`kill -0` asks
/// whether one lives) and tells nobody anything; so is every other comment line.
fn product_part(source: &str) -> String {
    let end = TEST_MODULE_MARKERS
        .iter()
        .filter_map(|marker| source.find(marker))
        .min()
        .unwrap_or(source.len());
    let product = &source[..end];
    let help = makes_help(product);
    product
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with("//") || (help && line.starts_with("///"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The texts under scan: the crates' sources outside their `tests` folders, and the guides under
/// `docs`. Limits: the scan stops at a source file's test module (either marker above), so a text
/// after that module is not read. It reads every guide except the conformance document, which lists the words of a
/// source check and gives no person an instruction.
fn texts() -> Vec<(PathBuf, String)> {
    let mut sources = Vec::new();
    files(&repository().join("crates"), &["rs"], &mut sources);
    let mut guides = Vec::new();
    files(&repository().join("docs"), &["md"], &mut guides);
    let in_folder = |path: &Path, folder: &str| {
        path.components()
            .any(|component| component.as_os_str() == folder)
    };
    let sources = sources
        .into_iter()
        .filter(|path| !in_folder(path, "tests"))
        .filter_map(|path| {
            let text = product_part(&std::fs::read_to_string(&path).ok()?);
            Some((path, text))
        });
    let guides = guides
        .into_iter()
        .filter(|path| !in_folder(path, "conformance"))
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            Some((path, text))
        });
    sources.chain(guides).collect()
}

/// The words after `prefix` in `text`: the letters and hyphens that follow it.
fn words_after<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text.match_indices(prefix)
        .map(|(at, _)| {
            let rest = &text[at + prefix.len()..];
            let end = rest
                .find(|character: char| !(character.is_ascii_alphanumeric() || character == '-'))
                .unwrap_or(rest.len());
            &rest[..end]
        })
        .collect()
}

/// A text that tells a person to run `kr host <word>` names a command the program has: a command
/// that is not there yet is not named, and one that was taken out is not named after it.
#[test]
fn every_kr_host_command_a_text_names_exists() {
    let cli = kr_cli::cli::Cli::command();
    let host = cli.find_subcommand("host").expect("kr has `host`");
    let known: Vec<&str> = host
        .get_subcommands()
        .map(clap::Command::get_name)
        .collect();
    assert!(
        known.contains(&"stop"),
        "kr host stop is a command: {known:?}"
    );
    assert!(
        known.contains(&"restart"),
        "kr host restart is a command: {known:?}"
    );
    // The Windows boundary's texts name `kr host boundary` before the program has that command.
    // No program a release ships reads them: the crate is a dependency of no shipped program, and
    // none of its own programs is in a release. Remove this allowance when `kr host boundary` is
    // added to the program.
    let in_boundary_crate = |path: &Path| {
        path.components()
            .any(|component| component.as_os_str() == "kr-boundary-windows")
    };
    let mut unknown = Vec::new();
    for (path, text) in texts() {
        for word in words_after(&text, "kr host ") {
            if word == "boundary" && in_boundary_crate(&path) {
                continue;
            }
            if !word.is_empty()
                && word
                    .chars()
                    .next()
                    .is_some_and(|first| first.is_ascii_lowercase())
                && !known.contains(&word)
            {
                unknown.push(format!("{}: kr host {word}", path.display()));
            }
        }
    }
    assert!(
        unknown.is_empty(),
        "texts name a kr host command the program does not have:\n{}",
        unknown.join("\n")
    );
}

/// Each line of the remove guide that starts with `kr ` is a command this build takes: the command
/// line's own parser reads it, so a command that was renamed, or a flag that was taken out, fails
/// here and not on a person's computer.
#[test]
fn every_command_the_remove_guide_gives_is_one_this_build_takes() {
    use clap::Parser as _;

    let guide = std::fs::read_to_string(repository().join("docs/host/remove.md"))
        .expect("the remove guide is there");
    let commands: Vec<&str> = guide
        .lines()
        .filter(|line| line.starts_with("kr "))
        .collect();
    assert!(
        commands.len() >= 10,
        "the guide gives its commands as lines that start with `kr `: {commands:?}"
    );
    let refused: Vec<String> = commands
        .iter()
        .filter_map(|line| {
            kr_cli::cli::Cli::try_parse_from(line.split_whitespace())
                .err()
                .map(|error| format!("{line}: {}", error.kind()))
        })
        .collect();
    assert!(
        refused.is_empty(),
        "the remove guide gives commands this build does not take:\n{}",
        refused.join("\n")
    );
}

/// The remove guide, read whole.
fn remove_guide() -> String {
    std::fs::read_to_string(repository().join("docs/host/remove.md"))
        .expect("the remove guide is there")
}

/// Text with every run of white space made one space, so that a sentence that the page wraps over
/// two lines is found whole.
fn flowed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The number of the step that line `at` of the guide stands in, from the heading above it, or
/// none for a section that is not a numbered step.
fn step_of(lines: &[&str], at: usize) -> Option<u32> {
    let heading = lines[..=at]
        .iter()
        .rev()
        .find(|line| line.starts_with("## "))?;
    heading
        .strip_prefix("## ")?
        .split_once(". ")?
        .0
        .parse()
        .ok()
}

/// The words of one section of the guide, from the heading that starts with `heading` to the next
/// heading, with white space made one space.
fn section(guide: &str, heading: &str) -> String {
    let mut inside = false;
    let mut found = Vec::new();
    for line in guide.lines() {
        if line.starts_with("## ") {
            inside = line.starts_with(heading);
        } else if inside {
            found.push(line);
        }
    }
    assert!(!found.is_empty(), "the guide has no section {heading:?}");
    flowed(&found.join("\n"))
}

/// The guide quotes the search path block as setup writes it: both marks and the one line between
/// them, for bash and zsh and for fish, each as a whole line in a block that the page marks as the
/// lines of a file, so a change to what setup writes fails here and the guide is changed with it.
/// The guide covers macOS and Linux, and a folder such as `/FOLDER` is not an absolute path on
/// Windows, where the lines are not written: the case is compiled for the systems the guide covers.
#[cfg(unix)]
#[test]
fn the_remove_guide_quotes_the_search_path_block_as_setup_writes_it() {
    use kr_cli::setup::path::{BEGIN, END, Syntax, line};

    let guide = remove_guide();
    let lines: Vec<&str> = guide.lines().collect();
    let folder = Path::new("/FOLDER");
    let posix_says = "These are lines in a file, not commands:";
    let fish_says = "It is a line in a file, not a command:";
    let wanted = [
        (BEGIN.to_owned(), posix_says),
        (END.to_owned(), posix_says),
        (
            line(Syntax::Posix, folder).expect("a line for a startup file of bash and zsh"),
            posix_says,
        ),
        (
            line(Syntax::Fish, folder).expect("a line for fish"),
            fish_says,
        ),
    ];
    for (expected, says) in &wanted {
        let at = lines
            .iter()
            .position(|stands| *stands == expected.as_str())
            .unwrap_or_else(|| panic!("the guide holds no whole line {expected:?}"));
        let opening = lines[..at]
            .iter()
            .rposition(|above| above.starts_with("```"))
            .unwrap_or_else(|| panic!("the line {expected:?} stands in no block"));
        assert_eq!(
            lines[opening], "```text",
            "the line {expected:?} stands in a block that is not marked as lines of a file"
        );
        let before = lines[..opening]
            .iter()
            .rev()
            .find(|above| !above.trim().is_empty())
            .copied()
            .unwrap_or_default();
        assert!(
            before.ends_with(says),
            "the block of {expected:?} is not announced by {says:?}; the line before it is {before:?}"
        );
    }
}

/// The steps stand numbered 1 to 12 in order, and each required command is on its own line in the
/// step that needs it, in the order the guide needs: the agents' entries and the sign-out before
/// the terminal profile's removal and the wait for no pending change, which come before the stop
/// because the host makes a change that waits for a program to quit; then the start, login item,
/// lingering and shell steps after the stop, and the check that nothing runs after the restart. A
/// step that is taken out, or moved past the one that needs it, fails here.
#[test]
fn the_remove_guide_keeps_its_required_steps_in_order() {
    let guide = remove_guide();
    let lines: Vec<&str> = guide.lines().collect();
    let numbers: Vec<u32> = lines
        .iter()
        .filter_map(|line| line.strip_prefix("## ")?.split_once(". ")?.0.parse().ok())
        .collect();
    assert_eq!(
        numbers,
        (1..=12).collect::<Vec<u32>>(),
        "the guide's steps are numbered 1 to 12, in order"
    );
    let required = [
        ("command -v kr", 1),
        ("kr host paths", 1),
        ("kr skill remove --agent claude-code --scope user", 4),
        ("kr skill remove --agent codex --scope user", 4),
        ("kr account sign-out", 5),
        ("kr host terminal-profile remove", 6),
        ("kr host terminal-profile status", 6),
        ("kr host stop", 6),
        ("kr host startup --clear", 7),
        ("kr host login-item remove", 7),
        ("kr host linger --disable", 7),
        ("kr shell remove", 8),
    ];
    let mut before: Option<usize> = None;
    for (step, number) in required {
        let at = lines
            .iter()
            .position(|line| *line == step)
            .unwrap_or_else(|| panic!("the guide has no line {step:?}"));
        assert!(
            before.is_none_or(|earlier| at > earlier),
            "the guide gives {step:?} before a step that it must follow"
        );
        assert_eq!(
            step_of(&lines, at),
            Some(number),
            "{step:?} is not in step {number}"
        );
        before = Some(at);
    }
    assert!(
        lines
            .iter()
            .enumerate()
            .any(|(at, line)| *line == "kr list" && step_of(&lines, at) == Some(9)),
        "the check that nothing runs, `kr list`, is not a line of step 9"
    );
}

/// The words and flags with which a line removes a file or a folder. The scan is a list of words
/// and cannot know every tool that removes something.
const REMOVALS: [&str; 17] = [
    "rm", "rmdir", "unlink", "shred", "srm", "trash", "rmtree", "find", "xargs", "-delete",
    "--delete", "-exec", "-execdir", "-ok", "-okdir", "-rf", "-fr",
];

/// The interpreters whose `-c` or `-e` runs a line that is given as one word.
const SHELLS: [&str; 9] = [
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "python3",
    "perl",
    "osascript",
];

/// What in `line` removes something: a removal word or flag, `git clean`, or an interpreter run
/// with `-c` or `-e`, in any kind of code, in a fence of any kind, in inline code and in running
/// prose.
fn removal_in(line: &str) -> Option<String> {
    let words: Vec<&str> = line
        .split(|character: char| {
            !(character.is_ascii_alphanumeric() || character == '-' || character == '_')
        })
        .filter(|word| !word.is_empty())
        .collect();
    for (at, word) in words.iter().enumerate() {
        if REMOVALS.contains(word) {
            return Some((*word).to_owned());
        }
        if let Some(next) = words.get(at + 1)
            && (*word == "git" && *next == "clean"
                || SHELLS.contains(word) && next.starts_with('-') && next.contains(['c', 'e']))
        {
            return Some(format!("{word} {next}"));
        }
    }
    None
}

/// The guide removes no folder by a line that a person pastes: no line of it, in or out of a
/// code block of any kind, in inline code or in prose, holds a removal word, a removal flag or a
/// shell run with `-c`. The two folders are named, and the person removes them with their own
/// tools.
#[test]
fn the_remove_guide_gives_no_line_that_removes_a_folder() {
    let guide = remove_guide();
    let lines: Vec<&str> = guide.lines().collect();
    assert!(
        lines.len() > 100 && lines.contains(&"kr host stop"),
        "the guide is read whole: {} lines",
        lines.len()
    );
    let removals: Vec<String> = lines
        .iter()
        .enumerate()
        .filter_map(|(at, line)| {
            removal_in(line).map(|word| format!("line {}: `{word}`: {line}", at + 1))
        })
        .collect();
    assert!(
        removals.is_empty(),
        "the guide holds a line that removes a folder:\n{}",
        removals.join("\n")
    );
}

/// The scan above reads each form of a removal that the guide must not give, and passes the
/// commands and the sentences that it does give.
#[test]
fn the_removal_scan_reads_every_form_it_names() {
    for line in [
        "rm -rf -- \"$d\"",
        "    rmdir \"$d\"",
        "find \"$d\" -type f -delete",
        "find \"$d\" -exec chmod u+w {} +",
        "sh -c 'rm -rf -- \"$d\"'",
        "bash -c 'echo'",
        "Run `unlink \"$d\"` now.",
        "echo \"$d\" | xargs echo",
        "trash \"$d\"",
        "find \"$d\" --delete",
        "shutil.rmtree(d)",
        "python3 -c 'print(1)'",
        "perl -e 'print 1'",
        "osascript -e 'tell application \"Finder\" to delete POSIX file d'",
        "git clean -fdx",
    ] {
        assert!(removal_in(line).is_some(), "the scan passes {line:?}");
    }
    for line in [
        "kr skill remove --agent codex --scope user",
        "Remove this folder with your own tools if you want it gone.",
        "grep -n -A2 -F '# >>> kalareach: kr on the search path >>>' ~/.zshrc",
        "security delete-generic-password -s KalaReach",
        "secret-tool clear service KalaReach",
    ] {
        assert!(removal_in(line).is_none(), "the scan stops {line:?}");
    }
}

/// The two files by which the guide tells a person that a folder is the product's are the ones the
/// code writes, taken from the code's own constant and path function and not typed again: the
/// store's record, named in the programs' step, and the identity file, named in the state step.
#[test]
fn the_markers_the_remove_guide_names_are_the_names_the_code_writes() {
    let store = kr_ipc::install::STORE_RECORD;
    let paths =
        kr_ipc::paths::HostPaths::new("runtime", "state").expect("paths are made from names alone");
    let identity_file = paths.environment_id_file();
    let identity = identity_file
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the identity file has a name");
    let guide = remove_guide();
    for (heading, name) in [("## 11. ", store), ("## 12. ", identity)] {
        let quoted = format!("`{name}`");
        assert!(
            section(&guide, heading).contains(&quoted),
            "the step that starts {heading:?} does not name {quoted}"
        );
    }
}

/// Each sentence that cures a fault of the page's earlier forms stands on the page, by the sentence:
/// deleting any of them fails here. Step 9: the restart where a logout does not end what the
/// service manager loaded, and the check that nothing runs, before the programs go. The keys: the
/// warning before the two commands that remove every installation's items, and that the state's
/// removal gives no promise about them. Step 10: a person's own lines in a start file stay. What
/// stays: the desktop application and an agent's helper.
#[test]
fn the_sentences_that_cure_the_remove_guides_faults_stand_on_the_page() {
    let guide = remove_guide();
    let text = flowed(&guide);
    let restart = section(&guide, "## 9. ");
    let at = |part: &str, sentence: &str| {
        part.find(sentence)
            .unwrap_or_else(|| panic!("the page lacks {sentence:?}"))
    };
    let lingering = at(
        &restart,
        "Restart the computer where lingering is still on (step 7 showed it)",
    );
    let mac = at(&restart, "Restart it on a Mac too");
    let alone = at(&restart, "A logout alone never clears the way to step 11.");
    let check = at(&restart, "It must say that no host is running.");
    let sessions = at(
        &restart,
        "Step 3's last `kr list` showed that no session was open, and a restart ends every program of this user that still ran.",
    );
    let each = at(
        &restart,
        "Run it in each environment that you used with these programs",
    );
    let stop = at(
        &restart,
        "Do not go on to step 11 until nothing runs anywhere.",
    );
    assert!(
        lingering < alone
            && mac < alone
            && alone < check
            && check < sessions
            && sessions < each
            && each < stop,
        "step 9 gives the restart, then the check that nothing runs, then the stop"
    );

    let keys = section(&guide, "## 12. ");
    let warning = at(
        &keys,
        "The two commands below remove the items of every KalaReach installation of this account, \
         not only this host's, test copies included. Run one of them only if this host is the only \
         KalaReach installation that ever ran as this user.",
    );
    let macos = at(&keys, "security delete-generic-password -s KalaReach");
    let linux = at(&keys, "secret-tool clear service KalaReach");
    assert!(
        warning < macos && warning < linux,
        "the warning comes before both commands that remove the keys"
    );
    for sentence in [
        "This host's items begin with the identity that step 1 kept, the text of `environment-id`, so that you can choose them by name.",
        "Removing the state or an item does not take that key back at the provider: revoke it there too.",
    ] {
        assert!(
            keys.contains(sentence),
            "the keys paragraph lacks {sentence:?}"
        );
    }
    assert!(
        !text.contains("of no use without the state"),
        "the page promises that the keys are of no use without the state"
    );

    let own = "Delete those three lines from each file that holds them, and nothing else. A line of your own between the marks stays.";
    assert!(
        section(&guide, "## 10. ").contains(own),
        "step 10 lacks the instruction to keep a person's own lines"
    );

    let stays = section(&guide, "## What stays");
    for sentence in [
        "The desktop application and an agent's running helper each make the state folder again, with a new identity, if either runs after step 12. Quit the application and stop the agent before step 11.",
        "A key that you gave the host for voice calls stays valid at the provider until you revoke it there.",
        "The phone keeps this computer in its \"Computers\" place until you forget it there.",
    ] {
        assert!(
            stays.contains(sentence),
            "\"What stays\" lacks {sentence:?}"
        );
    }
}

/// The page tells a person, by the sentence, where each folder is and how to know it, and that the
/// folders are named and not removed by a pasted line: the folders that step 1 keeps, the variables
/// that move them, the marker of each folder, the store that every installation of this user runs
/// from, a state folder that holds other things, the runtime folder's fallback, what a person has
/// after each group of steps, and the end of each repeat.
#[test]
fn the_remove_guide_names_the_folders_and_says_what_the_person_keeps_and_leaves() {
    let guide = remove_guide();
    let text = flowed(&guide);
    for sentence in [
        "The page gives no command that removes a folder.",
        "The state folder follows `KR_STATE_DIR` and, on Linux, `XDG_STATE_HOME`.",
        "The runtime folder follows `KR_RUNTIME_DIR` and, on Linux, `XDG_RUNTIME_DIR` (on macOS it lies under `TMPDIR`, and where that variable is not set it is `/tmp/kalareach-` followed by your user number).",
        "On macOS it lies under `TMPDIR`, or is `/tmp/kalareach-` followed by your user number where that variable is not set",
        "the file that only the product's own programs write there",
        "Nothing needs to be put back.",
        "The store of programs follows `XDG_DATA_HOME` on Linux, and no variable on macOS.",
        "follow the folders that step 1 gave you, in the environment that you are removing, and no other folder.",
        "Write down every answer below",
        "no command of `kr` prints it.",
        "open the file `environment-id` at the top of the state folder and write down its text.",
        "write down the files that it lists after `path_files`.",
        "Remove this folder with your own tools if you want it gone, and only if it is the folder that step 1 kept.",
        "Remove this folder with your own tools if you want it gone, and only if it is the folder that step 1 printed.",
        "The store serves every installation of this user.",
        "loses them with it, and then has start entries that call programs that are gone.",
        "is never removed whole.",
        "Leave such a folder as it is.",
        "where that variable is not set, and under WSL, it is `~/.cache/kalareach/run`, which nothing clears.",
        "`kr skill remove` asks the running host to remove the recorded entries, which is why this step comes before the host stops.",
        "It has no record of an entry that you wrote yourself.",
        "Check what the removal command kept. Hooks you changed or that the host cannot account for may still run.",
        "If the outcome is unknown, check the status before trying again.",
        "If the removal was interrupted, run the command again while the host is running.",
        "Before this step, quit the KalaReach desktop application and stop every agent that still runs a KalaReach helper.",
        "A command that fails twice also stops you: report what it printed and go no further.",
        "## Where you stand after each group of steps",
        "After steps 1 to 3",
        "When you have performed steps 4 through 6, the host is signed out and the daemon is stopped.",
        "Setup respects a recorded user removal. If you want to reconnect, start the host and [install the tools explicitly](setup.md#agent-connections) for each agent that you want to use.",
        "After steps 7 to 10",
        "After step 11",
        "After step 12",
    ] {
        assert!(text.contains(sentence), "the guide lacks {sentence:?}");
    }
    for gone in [
        "the guarded lines",
        "names every element that it leaves",
        "It names the elements that it recorded and leaves",
        "the agents' entries are gone",
        "`kr setup` connects the agents again",
        "and the system clears it",
        "and list no session",
        "no more than five times",
    ] {
        assert!(!text.contains(gone), "the guide still says {gone:?}");
    }
}

/// Each instruction to run a command again has an end, in its own step: three runs of the list of
/// sessions in step 3, the third run of the stop in step 6, the second try of the check in step 9,
/// and the twentieth run of the key command in step 12, after which the rest goes by name.
#[test]
fn each_repeat_the_remove_guide_asks_for_ends_in_its_own_step() {
    let guide = remove_guide();
    for (step, sentence) in [
        (
            "## 3. ",
            "Do this up to three times; if a session is still listed after the third run, stop and report what `kr list` printed.",
        ),
        (
            "## 6. ",
            "run it again, up to three times; if the third run still reports one, stop and report what it printed.",
        ),
        (
            "## 9. ",
            "if it still shows after the second try, stop and report what it printed.",
        ),
        (
            "## 12. ",
            "if the twentieth run still finds one, stop, and remove the rest by name in the key manager, as the last paragraph says",
        ),
    ] {
        assert!(
            section(&guide, step).contains(sentence),
            "the step that starts {step:?} lacks {sentence:?}"
        );
    }
}

/// The command that turns lingering off is for Linux alone: the block that holds `kr host linger
/// --disable` holds exactly it and `kr host linger`, and the sentence before that block begins "On
/// Linux only", so that a person on a Mac does not paste a command that stops them. The line moved
/// back into step 7's first block, or the sentence taken out, fails here.
#[test]
fn the_remove_guide_gives_the_lingering_command_to_linux_alone() {
    let guide = remove_guide();
    let lines: Vec<&str> = guide.lines().collect();
    let at = lines
        .iter()
        .position(|line| *line == "kr host linger --disable")
        .expect("the guide has the line `kr host linger --disable`");
    let opening = lines[..at]
        .iter()
        .rposition(|above| above.starts_with("```"))
        .expect("the line stands in a block");
    let closing = at
        + lines[at..]
            .iter()
            .position(|below| below.starts_with("```"))
            .expect("the block is closed");
    assert_eq!(
        lines[opening + 1..closing].to_vec(),
        ["kr host linger --disable", "kr host linger"],
        "the block of `kr host linger --disable` holds those two lines alone"
    );
    let end = lines[..opening]
        .iter()
        .rposition(|above| !above.trim().is_empty())
        .expect("a sentence stands before the block")
        + 1;
    let start = lines[..end]
        .iter()
        .rposition(|above| above.trim().is_empty())
        .map_or(0, |blank| blank + 1);
    let announcement = flowed(&lines[start..end].join("\n"));
    assert!(
        announcement.starts_with("On Linux only"),
        "the block is not announced for Linux alone: {announcement:?}"
    );
    assert!(
        announcement.ends_with(':'),
        "the sentence does not lead into the block: {announcement:?}"
    );
}

/// The README lists setup's steps as the plan runs them: one numbered item for each step, in the
/// plan's order, each beginning with the words that tell the step. A step added to the plan
/// stops the `match` below until the README names it.
#[test]
fn the_readme_lists_setup_steps_as_the_plan_runs_them() {
    use kr_cli::setup::plan::Step;
    let words = |step: Step| match step {
        Step::Check => "The system check",
        Step::Path => "`kr` on your search path",
        Step::Shell => "The shell entry",
        Step::Startup => "How KalaReach starts",
        Step::Network => "The network",
        Step::Start => "The start of the daemon",
        Step::Login => "Start at login",
        Step::Boot => "On Linux, start at boot",
        Step::Linger => "On Linux, the lingering setting",
        Step::Power => "On every computer, keeping the computer awake",
        Step::Terminals => "On macOS and Linux, new terminal windows as sessions",
        Step::Agents => {
            "Supports Claude Code and Codex. Looks on your path and can add hooks in your settings. Honors recorded removals."
        }
        Step::Account => "Signing this computer in",
        Step::Pair => "Pairing your phone",
    };
    let readme = std::fs::read_to_string(repository().join("README.md")).expect("the README");
    let lines: Vec<&str> = readme.lines().collect();
    let first = lines
        .iter()
        .position(|line| line.ends_with("in the listed order:"));
    let mut items: Vec<(u32, String)> = Vec::new();
    for line in lines[first.expect("the README introduces the list") + 2..]
        .iter()
        .take_while(|line| !line.is_empty())
    {
        match line
            .split_once(". ")
            .and_then(|(number, rest)| Some((number.parse().ok()?, rest)))
        {
            Some((number, rest)) => items.push((number, rest.to_owned())),
            None => items
                .last_mut()
                .expect("an item")
                .1
                .push_str(&format!(" {}", line.trim())),
        }
    }
    let wanted: Vec<(u32, &str)> = (1..)
        .zip(Step::ALL)
        .map(|(n, step)| (n, words(step)))
        .collect();
    assert_eq!(
        items.len(),
        wanted.len(),
        "the README lists {} steps: {items:?}",
        items.len()
    );
    for ((number, text), (at, begins)) in items.iter().zip(wanted) {
        assert!(
            *number == at && text.starts_with(begins),
            "item {at} begins {begins:?}: {text}"
        );
    }
}

/// A text that tells a person to end a process by force says `kill -KILL`, or `taskkill /F`: a
/// plain `kill` is a request that a daemon in the middle of a write does not obey.
#[test]
fn every_kill_a_text_gives_is_the_forced_one() {
    let mut plain = Vec::new();
    for (path, text) in texts() {
        for signal in words_after(&text, "kill -") {
            if signal != "KILL" && signal != "9" {
                plain.push(format!("{}: kill -{signal}", path.display()));
            }
        }
        for (at, _) in text.match_indices("taskkill") {
            let tail: String = text[at..].chars().take(14).collect();
            if !tail.contains("/F") {
                plain.push(format!("{}: {tail}", path.display()));
            }
        }
    }
    assert!(
        plain.is_empty(),
        "texts give a kill that is not the forced one:\n{}",
        plain.join("\n")
    );
}

/// A source whose test module is private: its product text is read, and nothing from `mod ` on.
#[test]
fn a_private_test_module_ends_the_product_part() {
    let source = "const A: &str = \"kr host stop\";\n#[cfg(test)]\nmod tests {\n    const B: &str = \"taskkill\";\n}\n";
    let part = product_part(source);
    assert!(part.contains("kr host stop"), "{part}");
    assert!(!part.contains("taskkill"), "{part}");
}

/// A source whose test module is crate-visible and named `tests`: the same cut.
#[test]
fn a_crate_visible_test_module_ends_the_product_part() {
    let source = "const A: &str = \"kr host stop\";\n#[cfg(test)]\npub(crate) mod tests {\n    const B: &str = \"taskkill\";\n}\n";
    let part = product_part(source);
    assert!(part.contains("kr host stop"), "{part}");
    assert!(!part.contains("taskkill"), "{part}");
}

/// The cut is at the earlier marker, whichever form comes first: what stands inside the first
/// module is not product text, and what stands inside the second is not either. A crate-visible
/// module of another name is product text that the scan keeps, even where its name begins with
/// `tests`.
#[test]
fn the_product_part_ends_at_the_earlier_marker_only() {
    let private_first = "const A: &str = \"first\";\n#[cfg(test)]\nmod tests {\n    const M: &str = \"between\";\n}\n#[cfg(test)]\npub(crate) mod tests {\n    const B: &str = \"second\";\n}\n";
    let part = product_part(private_first);
    assert!(part.contains("first"), "{part}");
    assert!(
        !part.contains("between") && !part.contains("second"),
        "{part}"
    );

    let visible_first = "const A: &str = \"first\";\n#[cfg(test)]\npub(crate) mod tests {\n    const M: &str = \"between\";\n}\n#[cfg(test)]\nmod more {\n    const B: &str = \"second\";\n}\n";
    let part = product_part(visible_first);
    assert!(part.contains("first"), "{part}");
    assert!(
        !part.contains("between") && !part.contains("second"),
        "{part}"
    );

    for name in ["fixtures", "tests_more"] {
        let other_name = format!(
            "const A: &str = \"first\";\n#[cfg(test)]\npub(crate) mod {name} {{\n}}\nconst B: &str = \"second\";\n"
        );
        let part = product_part(&other_name);
        assert!(
            part.contains("first") && part.contains("second"),
            "{name}: {part}"
        );
    }
}
