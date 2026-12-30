// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The last thing that setup says: what to type next. The window that ran the install was open
//! before the lines in its shell's start file were there, so it needs a line typed to join.

use crate::paths;
#[cfg(unix)]
use crate::shell;
use crate::shell::Shell;

/// The shell that the person is in.
pub struct Current {
    /// Its program's name, such as `tcsh`.
    pub name: String,
    /// Which of the shells that have lines it is, if any.
    pub kind: Option<Shell>,
}

/// The shell that started the install, or else the person's login shell.
pub fn current() -> Current {
    let name = parent().map(|name| clean(&name)).filter(|name| is_shell(name));
    let name = name.or_else(login_shell).unwrap_or_default();
    Current { kind: kind(&name), name }
}

/// `fresh` is a first install. One over another only says what this window needs.
pub fn say(fresh: bool, added: &[Shell]) {
    let current = current();
    let shell = current.kind.filter(|kind| added.contains(kind));
    // A session, or a window whose start file has put `kr` on the PATH: it needs nothing.
    let ours = paths::bin().parent().map(ToOwned::to_owned);
    let has_it = std::env::var_os("KR_SESSION").is_some()
        || std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|folder| Some(folder) == ours));
    if !fresh && has_it {
        return;
    }
    println!();
    match shell {
        Some(shell) if shell.joins() => {
            if fresh {
                // Not cmd, on Windows: it has no start file that is safe to change.
                #[cfg(windows)]
                let windows = if added.contains(&Shell::GitBash) {
                    "PowerShell and Git Bash"
                } else {
                    "PowerShell"
                };
                #[cfg(unix)]
                let windows = "terminal";
                println!("New {windows} windows show up on your phone by themselves.");
                // Said below in full where this window is one of those.
                if !left_alone() {
                    let others = if cfg!(windows) {
                        "Command Prompt and terminals in editors"
                    } else {
                        "Terminals in editors and tmux"
                    };
                    println!("{others} don't: type kr there.");
                }
            }
            if has_it {
                println!();
            } else if left_alone() {
                println!("KalaReach leaves windows like this one alone. To add it, type:");
                type_this(&full_path());
            } else if fresh {
                println!("This one was open before. To add it, type:");
                type_this(&reread(shell));
            } else {
                println!("To add this window to your phone, type:");
                type_this(&reread(shell));
            }
            if fresh {
                commands("kr");
            }
        }
        // Plain sh gets the command, but no session by itself.
        Some(shell) => {
            println!("With {shell}, windows don't show up by themselves. To use kr here, type:");
            type_this(&reread(shell));
            println!("kr           put this window on your phone");
            commands("kr");
        }
        None => {
            let name = if current.name.is_empty() { "this shell" } else { &current.name };
            println!("With {name}, windows don't show up by themselves. To add this one, type:");
            type_this(&full_path());
            println!("It takes status, pair, remove and help too.");
        }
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

/// The line that gives a window that is open what a new one gets.
fn reread(shell: Shell) -> String {
    #[cfg(windows)]
    {
        if shell == Shell::GitBash { "source ~/.bashrc" } else { ". $PROFILE" }.to_owned()
    }
    #[cfg(unix)]
    {
        let word = word(&shell::reread(shell), shell == Shell::Fish);
        match shell {
            Shell::Sh => format!(". {word}"),
            _ => format!("source {word}"),
        }
    }
}

fn full_path() -> String {
    #[cfg(windows)]
    return format!("& '{}'", paths::bin().display().to_string().replace('\'', "''"));
    #[cfg(unix)]
    word(&paths::bin(), false)
}

/// A path as it can be typed: with `~` for the home folder, or else in quotes.
#[cfg(unix)]
fn word(path: &std::path::Path, fish: bool) -> String {
    let plain = |text: &str| text.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c));
    let home = std::env::home_dir().unwrap_or_default();
    match path.strip_prefix(&home).ok().and_then(|rest| rest.to_str()) {
        Some(rest) if plain(rest) => format!("~/{rest}"),
        _ => String::from_utf8_lossy(&shell::quoted(path, fish)).into_owned(),
    }
}

/// Whether the shell lines leave this window alone.
#[cfg(unix)]
fn left_alone() -> bool {
    use std::os::fd::AsFd;
    // The install script gives us no input, so that the terminal is found by our output.
    let Ok(terminal) = std::io::stdout().as_fd().try_clone_to_owned() else { return false };
    let mut list = std::process::Command::new("sh");
    list.arg(paths::root().join("shell/alone.sh")).stdin(terminal);
    std::env::var_os("KR_OFF").is_some()
        || list.status().is_ok_and(|status| status.success())
        || crate::system::in_a_panel()
}

/// The same as in `shell/scripts/join.ps1`.
#[cfg(windows)]
fn left_alone() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let value = |name: &str| std::env::var(name).unwrap_or_default();
    std::env::var_os("KR_OFF").is_some()
        || ["TMUX", "STY", "ZELLIJ", "INSIDE_EMACS", "VIM_TERMINAL", "NVIM", "ZED_TERM"]
            .into_iter()
            .any(set)
        || value("TERM") == "dumb"
        || ["vscode", "zed"].contains(&value("TERM_PROGRAM").as_str())
        || value("TERMINAL_EMULATOR").starts_with("JetBrains")
        || value("__CFBundleIdentifier") == "com.apple.dt.Xcode"
        || value("__CFBundleIdentifier").starts_with("com.jetbrains.")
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

/// A parent that isn't a shell, such as `sudo` or a test, says nothing about the person.
fn is_shell(name: &str) -> bool {
    kind(name).is_some() || ["csh", "tcsh", "nu", "xonsh", "elvish", "ion", "cmd"].contains(&name)
}

#[cfg(unix)]
fn kind(name: &str) -> Option<Shell> {
    match name {
        "zsh" => Some(Shell::Zsh),
        "bash" => Some(Shell::Bash),
        "fish" => Some(Shell::Fish),
        "sh" | "dash" | "ash" | "busybox" | "ksh" | "mksh" => Some(Shell::Sh),
        _ => None,
    }
}

#[cfg(windows)]
fn kind(name: &str) -> Option<Shell> {
    match name {
        "powershell" => Some(Shell::WindowsPowerShell),
        "pwsh" => Some(Shell::PowerShell),
        "bash" => Some(Shell::GitBash),
        _ => None,
    }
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
