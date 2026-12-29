// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A folder that somebody else named is only gone to, whichever shell reads the line: nothing in
//! its name runs. With each shell that this machine has, and a real folder.

use super::Shell;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Quotes in every way that a shell has, a backslash, and what would run if a quote were closed or
/// left out. A file name on Windows has no `"`, no backslash and no new line.
#[cfg(unix)]
const NAME: &str =
    "it's \"q\" \\';touch p1;' '; touch p2 ;' $(touch p3) ; touch p4 `touch p5` [1] \u{a3}\nend";
#[cfg(windows)]
const NAME: &str = "it's '; md p1 ;' $(md p2) ; md p3 ; `p4` & md p5 & %PATH% ^ ! [1]";

/// A folder of that name, and what nothing may appear beside.
fn folder(test: &str, name: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("kr-quoting-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let inside = base.join(name);
    std::fs::create_dir_all(&inside).unwrap();
    (base, inside)
}

/// The line that goes there, as for a shell of this name.
fn line(shell: &str, inside: &Path) -> String {
    let shell = Shell { name: shell.to_owned(), marked: true, ..Shell::default() };
    shell.go(inside.to_str().unwrap())
}

/// Whether the shell says that it is in that folder. Windows may give one folder a short name and a
/// long one.
fn is_at(said: &str, inside: &Path) -> bool {
    std::fs::canonicalize(said).is_ok_and(|said| said == std::fs::canonicalize(inside).unwrap())
}

fn alone(base: &Path, inside: &Path) {
    let made: Vec<_> =
        std::fs::read_dir(base).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(made, vec![inside.to_path_buf()]);
    assert_eq!(std::fs::read_dir(inside).unwrap().count(), 0, "something ran in the folder");
}

#[cfg(unix)]
#[test]
fn a_posix_shell_or_fish_goes_to_the_folder_and_runs_nothing() {
    for (shell, args) in [
        ("sh", &["-c"][..]),
        ("bash", &["--norc", "--noprofile", "-c"][..]),
        ("zsh", &["-f", "-c"][..]),
        ("fish", &["--no-config", "-c"][..]),
    ] {
        if Command::new(shell).args(args).arg("exit 0").output().is_err() {
            continue;
        }
        let (base, inside) = folder(shell, NAME);
        let line = line(shell, &inside);
        // The bash of a Mac takes other bytes for keys at its prompt, where no locale is set.
        assert!(shell != "bash" || line.is_ascii(), "{line}");
        let script = format!("{line}\nprintf %s \"$PWD\"");
        let ran = Command::new(shell).args(args).arg(script).current_dir(&base).output().unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(said, inside.to_str().unwrap(), "{shell}: {ran:?}");
        alone(&base, &inside);
        std::fs::remove_dir_all(&base).unwrap();
    }
}

#[test]
fn powershell_goes_to_the_folder_and_runs_nothing() {
    if Command::new("pwsh").args(["-NoProfile", "-Command", "exit 0"]).output().is_err() {
        return;
    }
    let run = |inside: &Path, base: &Path| {
        let script = format!("{}\n[Console]::Write($PWD.ProviderPath)", line("powershell", inside));
        let encoded: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let ran = Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
            .arg(data_encoding::BASE64.encode(&encoded))
            .current_dir(base)
            .output()
            .unwrap();
        String::from_utf8_lossy(&ran.stdout).into_owned()
    };
    // PowerShell takes a backslash for a slash everywhere, so no line goes to a folder whose name
    // has one. It must run nothing all the same.
    for (test, name, goes) in [("pwsh", NAME.replace('\\', ""), true), ("back", NAME.into(), false)]
    {
        let (base, inside) = folder(test, &name);
        let said = run(&inside, &base);
        assert!(!goes || is_at(&said, &inside), "{said}");
        alone(&base, &inside);
        std::fs::remove_dir_all(&base).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn cmd_goes_to_the_folder_and_runs_nothing() {
    use std::os::windows::process::CommandExt;
    let (base, inside) = folder("cmd", NAME);
    // `/s` takes the outer quotes off and reads the rest as it stands.
    let ran = Command::new("cmd")
        .raw_arg(format!("/d /s /c \"{} && cd\"", line("cmd", &inside)))
        .current_dir(&base)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(is_at(said.trim_end(), &inside), "{ran:?}");
    alone(&base, &inside);
    std::fs::remove_dir_all(&base).unwrap();
}
