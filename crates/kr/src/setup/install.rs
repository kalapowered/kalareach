// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr setup`: puts this program in `~/.kalareach`, starts it at login and now, and shows the code
//! that a phone pairs with.

use super::{interrupt, uninstall};
use crate::agents::apps::KNOWN;
use crate::paths;
use crate::shell;
use crate::update::{VERSION, manifest, state, versions};
use anyhow::Context;
use std::io::IsTerminal;
use std::process::ExitCode;

pub fn run(args: &[String]) -> ExitCode {
    let test = match args {
        [] => false,
        [flag] if flag == "--test" => true,
        _ => {
            println!("kr setup            put KalaReach on this computer");
            println!("kr setup --test     and also get test versions");
            return ExitCode::FAILURE;
        }
    };
    if under_sudo() {
        println!("Run this again without sudo, so that KalaReach belongs to you.");
        return ExitCode::FAILURE;
    }
    interrupt::hold();
    let fresh = versions::installed().is_none();
    let result = place(test).and_then(|installed| {
        let shells = add_lines()?;
        anyhow::ensure!(!interrupt::asked(), "Stopped.");
        Ok((installed, shells))
    });
    let (installed, shells) = match result {
        Ok(done) => done,
        Err(error) => {
            // Nothing half done stays behind. An installation that was there keeps running.
            if fresh {
                uninstall::remove_all();
            }
            println!("KalaReach wasn't installed: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    interrupt::release();

    println!("KalaReach {installed} is installed in {}.", shown(&paths::root()));
    if shells.is_empty() {
        println!("Start it in a terminal with: {} ", shown(&paths::bin()));
    } else {
        println!("New terminals ({}) show up on your phone.", shells.join(", "));
    }
    start();
    let found = programs();
    if !found.is_empty() {
        println!("Found {}.", found.join(", "));
    }
    println!("To remove it again: kr uninstall");
    pair();
    ExitCode::SUCCESS
}

/// Copies this program in and points `bin/kr` to it. Returns the version that is installed now,
/// which is a newer one if there was one.
fn place(test: bool) -> anyhow::Result<String> {
    let _lock =
        versions::lock_updates()?.context("KalaReach is updating. Try again in a minute.")?;
    paths_are_private()?;
    if let Some(installed) = versions::installed()
        && manifest::is_newer(&installed, VERSION)
        && versions::program(&installed).exists()
    {
        return Ok(installed);
    }
    let this = std::env::current_exe()?;
    if this.canonicalize().ok() != versions::program(VERSION).canonicalize().ok() {
        versions::add(VERSION, &this).context("Couldn't copy the program.")?;
    }
    versions::point_to(VERSION).context("Couldn't set up the kr command.")?;
    state::change(|state| {
        state.test |= test;
        state.trial = None;
        // Somebody installs it on purpose, so it gets another chance.
        state.bad.retain(|version| version != VERSION);
    })?;
    Ok(VERSION.to_owned())
}

/// Has every new terminal join, in each shell that the person has.
fn add_lines() -> anyhow::Result<Vec<String>> {
    let mut added = Vec::new();
    for shell in shell::shells() {
        shell::add(shell).with_context(|| format!("Couldn't set up {shell}."))?;
        added.push(shell.to_string());
    }
    Ok(added)
}

fn paths_are_private() -> anyhow::Result<()> {
    let root = paths::root();
    std::fs::create_dir_all(&root).with_context(|| format!("Couldn't make {}.", shown(&root)))?;
    crate::system::make_private(&root)?;
    Ok(())
}

/// Starts it now and at every login. A failure isn't the end: the next `kr` starts it.
fn start() {
    let started = crate::system::install_service().and_then(|()| crate::system::ensure_main());
    match started {
        Ok(()) => println!("It runs now and starts by itself when you log in."),
        Err(error) => println!("It isn't running yet: {error:#}"),
    }
}

/// The programs that the phone gets a button for.
fn programs() -> Vec<&'static str> {
    let Some(path) = std::env::var_os("PATH") else { return Vec::new() };
    KNOWN
        .iter()
        .filter(|app| app.agent)
        .filter(|app| {
            std::env::split_paths(&path)
                .any(|folder| app.commands.iter().any(|command| folder.join(command).is_file()))
        })
        .map(|app| app.name)
        .collect()
}

/// Shows the code for the phone, which waits until a phone has used it.
fn pair() {
    let mut pair = std::process::Command::new(paths::bin());
    pair.arg("pair");
    // The install line is a pipe into a shell, so what a person types comes from the terminal.
    let typing = std::io::stdin().is_terminal()
        || std::fs::File::open("/dev/tty").is_ok_and(|terminal| {
            pair.stdin(terminal);
            true
        });
    if typing && std::io::stdout().is_terminal() {
        let _ = pair.status();
    } else {
        println!("To add your phone: kr pair");
    }
}

/// With `~` for the home folder, as people write it.
fn shown(path: &std::path::Path) -> String {
    let home = std::env::home_dir().unwrap_or_default();
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn under_sudo() -> bool {
    #[cfg(unix)]
    // SAFETY: a plain system call.
    let root = unsafe { libc::geteuid() } == 0;
    #[cfg(windows)]
    let root = false;
    root && std::env::var_os("SUDO_USER").is_some()
}
