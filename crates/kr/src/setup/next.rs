// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The last thing that setup says: what to type next. The window that ran the install was open
//! before the lines in its shell's start file were there, so it needs a line typed to join.

use crate::plugins::apps;
use crate::shells::{Marks, Shell};
use crate::start_files::{Start, kr_in, typed};
use crate::{paths, plugins, window};
use std::path::PathBuf;
use unicode_width::UnicodeWidthStr;

/// The shell that the person is in.
pub struct Current {
    /// Its program's name, such as `tcsh`.
    name: String,
    /// None: we don't know it.
    pub shell: Option<Shell>,
}

/// The shell that started the install, or else the person's login shell.
pub fn current() -> Current {
    let name = parent().map(|name| clean(&name)).filter(|name| Shell::called(name).is_some());
    let name = name.or_else(login_shell).unwrap_or_default();
    Current { shell: Shell::called(&name), name }
}

/// `fresh` is a first install. One over another only says what this window needs. `files` are the
/// start files that got our line just now.
pub fn say(fresh: bool, added: &[Start], files: &[PathBuf]) {
    let current = current();
    let start = current.shell.as_ref().and_then(|shell| added.iter().find(|one| one.is(shell)));
    let again = start.and_then(Start::read_again);
    let joins = current.shell.as_ref().is_some_and(Shell::joins);
    // A session, or a window whose start file has put `kr` on the PATH: it needs nothing.
    let ours = paths::bin().parent().map(ToOwned::to_owned);
    let has_it = std::env::var_os("KR_SESSION").is_some()
        || std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|folder| Some(folder) == ours));
    let as_administrator = window::more_rights_than_usual();
    let mut kr = "kr".to_owned();
    if fresh || !has_it || as_administrator {
        println!();
    }
    match (start, again) {
        // No line adds a window like this one.
        _ if as_administrator => {
            if fresh && !added.is_empty() {
                from_now_on(added, true);
                println!();
            }
            println!("{}", window::AS_ADMINISTRATOR);
            if fresh {
                println!();
                commands("kr");
            }
        }
        _ if !fresh && has_it => {}
        // In Command Prompt no line adds this window, but windows of the other shells join.
        _ if cfg!(windows) && !joins && !added.is_empty() => {
            if fresh {
                from_now_on(added, true);
            }
            if has_it {
                println!();
            } else {
                println!("This window was open before and doesn't know kr yet. To add it, type:");
                type_this(&full_path(&current.name));
            }
            if fresh {
                commands("kr");
            }
        }
        (Some(_), Some(again)) if joins => {
            let alone = window::left_alone();
            if fresh {
                // Said below in full where this window is one of those.
                from_now_on(added, !alone);
            }
            if has_it {
                println!();
            } else {
                println!("{}", from_before(fresh, alone));
                type_this(&if alone { full_path(&current.name) } else { again });
            }
            if fresh {
                commands("kr");
            }
        }
        // Plain sh gets the command, but no session by itself.
        (Some(start), Some(again)) => {
            let shell = start.shell.name();
            println!("With {shell}, windows don't show up by themselves. To use kr here, type:");
            type_this(&again);
            println!("kr           put this window on your phone");
            commands("kr");
        }
        _ => {
            let name = if current.name.is_empty() { "this shell" } else { &current.name };
            println!("With {name}, windows don't show up by themselves. To add this one, type:");
            type_this(&full_path(&current.name));
            println!("It takes status, pair, remove and help too.");
            kr = kr_in(&Shell::reading(&current.name));
        }
    }
    if !files.is_empty() {
        println!("\n{}", takes_out(files, &list(&names(added)), &kr));
    }
}

fn from_now_on(added: &[Start], and_others: bool) {
    let (windows, others) = windows(added);
    println!("New {windows} windows show up on your phone by themselves.");
    if and_others {
        println!("{others} don't: type kr there.");
    }
}

/// What a window from before the install is told, in front of the line to type. Its shell has never
/// heard of `kr`, so that is said before the commands. On Windows the install script has told it.
fn from_before(fresh: bool, alone: bool) -> &'static str {
    match (cfg!(windows), alone, fresh) {
        (true, true, _) => "KalaReach leaves windows like this one alone. To add it, type:",
        (true, _, true) => {
            "Windows that are open already, like this one, don't yet. To add one, type in it:"
        }
        (true, ..) => "To add this window to your phone, type:",
        (_, true, _) => {
            "KalaReach leaves windows like this one alone, and they don't know kr yet.\n\
             To add one, type this first:"
        }
        (_, _, true) => {
            "Windows that are open already, like this one, don't, and they don't know kr yet.\n\
             Type this in them first:"
        }
        _ => "This window doesn't know kr yet. To add it to your phone, type:",
    }
}

/// What the install put into the person's own files, and how that goes away. Windows has long names
/// for some of them, and there the shells say which ones they are.
fn takes_out(files: &[PathBuf], shells: &str, kr: &str) -> String {
    let fits = |line: &str| line.width() <= 80;
    let shown: Vec<String> = files.iter().map(|file| paths::shown(file)).collect();
    let mut added = format!("It added a line to {}.", list(&shown));
    if !fits(&added) && !shells.is_empty() {
        let which = if files.len() == 1 { "file" } else { "files" };
        added = format!("It added a line to the start {which} of {shells}.");
    }
    let undo = format!("{kr} uninstall takes it out again.");
    let line = format!("{added} {undo}");
    if fits(&line) { line } else { format!("{added}\n{undo}") }
}

/// Which windows join by themselves, and which don't. On Windows each shell has its own.
fn windows(added: &[Start]) -> (String, String) {
    if cfg!(unix) {
        let all = plugins::all();
        let here = |command: &String| apps::program(command).is_some();
        let panes = all
            .iter()
            .filter(|plugin| plugin.program.panes && plugin.program.commands.iter().any(here));
        let mut others: Vec<&str> = panes.map(|plugin| &*plugin.name).collect();
        others.push("editors");
        return ("terminal".to_owned(), format!("Those in {}", list(&others)));
    }
    // Without a start file that is safe to change.
    let mut others = Shell::one_of_each();
    others.retain(|shell| shell.marks() != Marks::None && !shell.joins());
    let mut others: Vec<&str> = others.iter().map(Shell::name).collect();
    others.push("terminals in editors");
    (list(&names(added)), list(&others))
}

fn names(added: &[Start]) -> Vec<&str> {
    short(added.iter().map(|start| start.shell.name()).collect())
}

/// Without those that end in the words of another one, which go without saying.
fn short(names: Vec<&str>) -> Vec<&str> {
    let ends = |name: &str, one: &&str| name.strip_suffix(one).is_some_and(|it| it.ends_with(' '));
    names.iter().copied().filter(|name| !names.iter().any(|one| ends(name, one))).collect()
}

/// `a, b and c`.
pub fn list<T: AsRef<str>>(names: &[T]) -> String {
    let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
    match &names[..] {
        [before @ .., last] if !before.is_empty() => format!("{} and {last}", before.join(", ")),
        _ => names.concat(),
    }
}

fn type_this(line: &str) {
    println!("\n    {line}\n");
}

fn commands(kr: &str) {
    println!("{kr} status    what is running here");
    println!("{kr} pair      add a phone");
    println!("{kr} remove    remove a phone");
    println!("{kr} help      all commands");
}

/// What starts `kr` by its path, in a shell of this name.
fn full_path(shell: &str) -> String {
    let shell = Shell::reading(shell);
    if cfg!(windows) {
        let path = paths::bin().display().to_string();
        return shell.to_run(&path).unwrap_or(path);
    }
    typed(&paths::bin(), &shell)
}

/// The program that started the install. The install script says which process that was, because
/// its own `sh` stands between; without the script it is our parent.
#[cfg(unix)]
fn parent() -> Option<String> {
    let said = std::env::var("KR_FROM").ok().and_then(|number| number.parse().ok());
    // SAFETY: getppid has no conditions.
    kr_hold::program(said.unwrap_or_else(|| unsafe { libc::getppid() }))
}

/// `irm | iex` runs in the PowerShell that the person is in, and that one starts us. In another
/// shell people type `powershell -c "irm ... | iex"`, and the install script says so.
#[cfg(windows)]
fn parent() -> Option<String> {
    let all = kr_hold::windows::console::processes();
    above(&all, std::process::id(), std::env::var_os("KR_FROM_COMMAND").is_some())
}

/// The shell above `process`, or the one that it was started from for this one `command`. That one
/// may have been started by something that is no shell, such as the Run box.
#[cfg(any(windows, test))]
fn above(
    all: &std::collections::HashMap<u32, (u32, String)>,
    process: u32,
    command: bool,
) -> Option<String> {
    let parent = |process| {
        let (parent, _) = all.get(&process)?;
        all.get(parent).map(|(_, name)| (*parent, name.clone()))
    };
    let (number, name) = parent(process)?;
    let typed_in =
        parent(number).filter(|(_, name)| command && Shell::called(&clean(name)).is_some());
    Some(typed_in.map_or(name, |(_, name)| name))
}

/// `-zsh`, `zsh-5.9` and `pwsh.exe` as `zsh` and `pwsh`.
fn clean(name: &str) -> String {
    let name = name.trim_start_matches('-').to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    name.split_once('-').map_or(name, |(first, _)| first).to_owned()
}

#[cfg(unix)]
fn login_shell() -> Option<String> {
    let shell = kr_hold::user()?.shell;
    Some(clean(shell.file_name()?.to_str()?))
}

#[cfg(windows)]
fn login_shell() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(files: &[&str], shells: &str) -> String {
        let files: Vec<PathBuf> = files.iter().map(|file| paths::home().join(file)).collect();
        let said = takes_out(&files, shells, "kr");
        assert!(said.lines().all(|line| line.width() <= 80), "{said}");
        said.replace('\\', "/")
    }

    #[test]
    fn a_window_from_before_is_told_that_it_does_not_know_kr_yet() {
        for (fresh, alone) in [(true, false), (true, true), (false, false), (false, true)] {
            let said = from_before(fresh, alone);
            assert_eq!(said.contains("know kr yet"), cfg!(unix), "{said}");
            assert!(said.ends_with(':') && said.lines().all(|line| line.len() <= 80), "{said}");
        }
    }

    #[test]
    fn a_line_that_another_shell_gave_to_powershell_was_typed_in_that_one() {
        let all = [
            (1, 0, "explorer.exe"),
            (2, 1, "bash.exe"),
            (3, 2, "powershell.exe"),
            (4, 3, "kr.exe"),
        ]
        .map(|(number, by, name)| (number, (by, name.to_owned())));
        let mut all = std::collections::HashMap::from(all);
        assert_eq!(above(&all, 4, true).as_deref(), Some("bash.exe"));
        // Somebody who went into PowerShell first is there.
        assert_eq!(above(&all, 4, false).as_deref(), Some("powershell.exe"));
        all.insert(2, (1, "explorer.exe".to_owned()));
        assert_eq!(above(&all, 4, true).as_deref(), Some("powershell.exe"));
    }

    #[test]
    fn it_names_the_files_with_our_line_and_what_takes_it_out() {
        assert_eq!(
            said(&[".bashrc"], "bash"),
            "It added a line to ~/.bashrc. kr uninstall takes it out again."
        );
        assert_eq!(
            said(&[".bashrc", ".bash_profile", ".zshrc"], "bash and zsh"),
            "It added a line to ~/.bashrc, ~/.bash_profile and ~/.zshrc.\n\
             kr uninstall takes it out again."
        );
        assert_eq!(
            said(
                &[".bashrc", ".config/fish/conf.d/kalareach.fish", ".zshrc"],
                "bash, fish and zsh"
            ),
            "It added a line to ~/.bashrc, ~/.config/fish/conf.d/kalareach.fish and ~/.zshrc.\n\
             kr uninstall takes it out again."
        );
    }

    #[test]
    fn a_shell_without_our_lines_gets_a_kr_that_it_finds() {
        let files = [paths::home().join(".bashrc")];
        let said = takes_out(&files, "bash", "~/.kalareach/bin/kr").replace('\\', "/");
        let undo = "~/.kalareach/bin/kr uninstall takes it out again.";
        assert_eq!(said, format!("It added a line to ~/.bashrc. {undo}"));
    }

    #[test]
    fn only_a_longer_name_of_the_same_words_goes_without_saying() {
        let windows = vec!["Git Bash", "PowerShell", "Windows PowerShell"];
        assert_eq!(short(windows), ["Git Bash", "PowerShell"]);
        assert_eq!(short(vec!["bash", "fish", "sh", "zsh"]), ["bash", "fish", "sh", "zsh"]);
    }

    #[test]
    fn where_the_files_have_long_names_it_names_the_shells() {
        let five = "Documents/WindowsPowerShell/Microsoft.PowerShell_profile.ps1";
        let seven = "Documents/PowerShell/Microsoft.PowerShell_profile.ps1";
        assert_eq!(
            said(&[five], "Windows PowerShell"),
            "It added a line to the start file of Windows PowerShell.\n\
             kr uninstall takes it out again."
        );
        // A letter can be two columns wide.
        assert_eq!(
            said(&[&format!("{}/.zshrc", "設".repeat(30))], "zsh"),
            "It added a line to the start file of zsh. kr uninstall takes it out again."
        );
        assert_eq!(
            said(&[".bashrc", ".bash_profile", seven, five], "Git Bash and PowerShell"),
            "It added a line to the start files of Git Bash and PowerShell.\n\
             kr uninstall takes it out again."
        );
    }
}
