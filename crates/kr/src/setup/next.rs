// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The last thing that setup says: what to type next. The window that ran the install was open
//! before the lines in its shell's start file were there, so it needs a line typed to join.

use crate::plugins::apps;
use crate::shells::{Marks, Shell};
use crate::start_files::{Start, typed};
use crate::{paths, plugins, window};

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

/// `fresh` is a first install. One over another only says what this window needs.
pub fn say(fresh: bool, added: &[Start]) {
    let current = current();
    let start = current.shell.as_ref().and_then(|shell| added.iter().find(|one| one.is(shell)));
    let again = start.and_then(Start::read_again);
    // A session, or a window whose start file has put `kr` on the PATH: it needs nothing.
    let ours = paths::bin().parent().map(ToOwned::to_owned);
    let has_it = std::env::var_os("KR_SESSION").is_some()
        || std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|folder| Some(folder) == ours));
    if !fresh && has_it {
        return;
    }
    println!();
    match (start, again) {
        (Some(start), Some(again)) if start.shell.joins() => {
            if fresh {
                let (windows, others) = windows(added);
                println!("New {windows} windows show up on your phone by themselves.");
                // Said below in full where this window is one of those.
                if !window::left_alone() {
                    println!("{others} don't: type kr there.");
                }
            }
            if has_it {
                println!();
            } else if window::left_alone() {
                println!("KalaReach leaves windows like this one alone. To add it, type:");
                type_this(&full_path(&current.name));
            } else if fresh {
                println!(
                    "Windows that are open already, like this one, don't yet. To add one, type in it:"
                );
                type_this(&again);
            } else {
                println!("To add this window to your phone, type:");
                type_this(&again);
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
        }
    }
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
    let names: Vec<&str> = added.iter().map(|start| start.shell.name()).collect();
    // A name that ends in another one goes without saying.
    let covered = |name: &str| names.iter().any(|one| *one != name && name.ends_with(one));
    let join: Vec<&str> = names.iter().copied().filter(|name| !covered(name)).collect();
    // Without a start file that is safe to change.
    let mut others = Shell::one_of_each();
    others.retain(|shell| shell.marks() != Marks::None && !shell.joins());
    let mut others: Vec<&str> = others.iter().map(Shell::name).collect();
    others.push("terminals in editors");
    (list(&join), list(&others))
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

/// `irm | iex` runs in the PowerShell that the person is in, and that one starts us.
#[cfg(windows)]
fn parent() -> Option<String> {
    let all = kr_hold::windows::console::processes();
    let (parent, _) = all.get(&std::process::id())?;
    all.get(parent).map(|(_, name)| name.clone())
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
