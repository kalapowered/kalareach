// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which start files each shell reads, and the lines that go into them.

use super::files::{quoted, write_files};
use super::{Shell, block};
use crate::{hold, paths};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The shells that this person has: their login shell, and any other that they have set up.
pub fn shells() -> Vec<Shell> {
    let home = home();
    let login = hold::user().map(|user| user.shell);
    let login = login.as_deref().and_then(Path::file_name);
    Shell::ALL
        .into_iter()
        .filter(|&shell| {
            if shell == Shell::Sh {
                return login
                    .is_some_and(|name| ["sh", "ash", "dash"].iter().any(|&sh| name == sh));
            }
            installed(shell)
                && (login.is_some_and(|name| name == shell.name()) || set_up(shell, &home))
        })
        .collect()
}

/// Adds the lines to the start files of this shell. Doing it twice changes nothing.
pub fn add(shell: Shell) -> io::Result<()> {
    write_files()?;
    let home = home();
    for file in reads(shell, &home) {
        block::add(&file, &lines(shell, &file, &home))?;
    }
    Ok(())
}

/// Whether the shell of this name loads our lines, so that it says when it is at its prompt.
pub fn has_lines(name: &str) -> bool {
    let shell = Shell::ALL.into_iter().find(|shell| shell.joins() && shell.name() == name);
    shell.is_some_and(|shell| reads(shell, &home()).iter().any(|file| block::is_in(file)))
}

/// The start file that a window which is open already loads, to get what a new one gets. bash on a
/// Mac has two with the lines, and its windows there are login shells, which read the second.
pub fn reread(shell: Shell) -> PathBuf {
    reads(shell, &home()).pop().unwrap_or_default()
}

/// Takes the lines out again and leaves the rest of each file as it was.
pub fn remove(shell: Shell) -> io::Result<()> {
    let home = home();
    let mut files = reads(shell, &home);
    // Everywhere that the lines may have gone before the person changed their setup.
    match shell {
        Shell::Zsh => files.push(home.join(".zshrc")),
        Shell::Bash => {
            files.extend([".bash_profile", ".bash_login", ".profile"].map(|name| home.join(name)));
        }
        Shell::Fish | Shell::Sh => {}
    }
    files.dedup();
    files.iter().try_for_each(|file| block::remove(file))
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| "/".into())
}

fn installed(shell: Shell) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let usual = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].map(PathBuf::from);
    usual
        .into_iter()
        .chain(std::env::split_paths(&path))
        .any(|folder| folder.join(shell.name()).is_file())
}

fn set_up(shell: Shell, home: &Path) -> bool {
    match shell {
        Shell::Zsh => zdotdir(home).join(".zshrc").exists(),
        Shell::Bash => [".bashrc", ".bash_profile"].iter().any(|name| home.join(name).exists()),
        Shell::Fish => fish_config(home).exists(),
        Shell::Sh => false,
    }
}

/// The files that the lines go into.
fn reads(shell: Shell, home: &Path) -> Vec<PathBuf> {
    match shell {
        Shell::Zsh => vec![zdotdir(home).join(".zshrc")],
        Shell::Bash => {
            let mut files = vec![home.join(".bashrc")];
            // Terminal windows on a Mac start login shells. bash reads only the first of these that
            // is there, so a new one must not hide another.
            if cfg!(target_os = "macos") {
                let login =
                    [".bash_profile", ".bash_login", ".profile"].map(|name| home.join(name));
                let found = login.iter().find(|file| file.exists()).unwrap_or(&login[0]);
                files.push(found.clone());
            }
            files
        }
        Shell::Fish => vec![fish_config(home).join("conf.d/kalareach.fish")],
        Shell::Sh => vec![home.join(".profile")],
    }
}

fn fish_config(home: &Path) -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    base.filter(|path| path.is_absolute()).unwrap_or_else(|| home.join(".config")).join("fish")
}

/// Where zsh looks for `.zshrc`. It is often set in `.zshenv` without being exported, so zsh is
/// asked.
fn zdotdir(home: &Path) -> PathBuf {
    let set = std::env::var_os("ZDOTDIR").filter(|folder| !folder.is_empty());
    set.map(PathBuf::from).or_else(ask_zsh).unwrap_or_else(|| home.to_path_buf())
}

fn ask_zsh() -> Option<PathBuf> {
    let mut zsh = Command::new("zsh")
        // The NUL keeps apart what .zshenv itself may print.
        .args(["-c", r#"printf '\0%s' "$ZDOTDIR""#])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + Duration::from_secs(5);
    while zsh.try_wait().ok()?.is_none() {
        if Instant::now() > until {
            let _ = zsh.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let said = zsh.wait_with_output().ok()?.stdout;
    let folder = said.rsplit(|&byte| byte == 0).next()?;
    let folder = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(folder);
    Some(PathBuf::from(folder)).filter(|folder| folder.is_absolute())
}

/// The one line that loads the rest. It does nothing and says nothing when `kr` is gone.
fn lines(shell: Shell, into: &Path, home: &Path) -> Vec<u8> {
    let root = paths::root();
    // bash and plain sh both read `~/.profile`, so what goes in there has to suit both.
    let profile = into == home.join(".profile");
    let file = if profile { "shell/start.sh".to_owned() } else { format!("shell/start.{shell}") };
    // Written with `$HOME`, so that dotfiles that move between machines keep working.
    let word = if root == home.join(".kalareach") {
        format!("\"$HOME/.kalareach/{file}\"").into_bytes()
    } else {
        quoted(&root.join(file), shell == Shell::Fish)
    };
    let (before, between): (&[u8], &[u8]) = match shell {
        Shell::Fish => (b"test -r ", b"; and source "),
        _ => (b"[ -r ", b" ] && . "),
    };
    [before, &word, between, &word].concat()
}
