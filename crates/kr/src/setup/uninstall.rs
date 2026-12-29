// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr uninstall`: after one question, the service, the lines and the folder are gone. Terminals
//! that are open keep running until they are closed.

use crate::paths;
use crate::shell::{self, Shell};
use crate::update::{self, versions};
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

pub fn run(args: &[String]) -> ExitCode {
    let yes = match args {
        [] => false,
        [flag] if flag == "--yes" => true,
        _ => {
            println!("kr uninstall         take KalaReach off this computer");
            println!("kr uninstall --yes   without asking");
            return ExitCode::FAILURE;
        }
    };
    if !yes && !confirmed() {
        println!("Nothing was removed.");
        return ExitCode::FAILURE;
    }
    let Ok(Some(_lock)) = versions::lock_updates() else {
        println!("KalaReach is updating. Try again in a minute.");
        return ExitCode::FAILURE;
    };
    if remove_all() {
        println!("KalaReach is removed. Open terminals keep running until you close them.");
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn confirmed() -> bool {
    if !std::io::stdin().is_terminal() {
        println!("Run `kr uninstall` in a terminal, or add --yes.");
        return false;
    }
    print!("Remove KalaReach from this computer? Your phones can't connect any more. [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    matches!(answer.trim(), "y" | "Y" | "yes" | "Yes")
}

/// Takes everything off, as far as it can. Says what it couldn't remove.
pub fn remove_all() -> bool {
    let mut clean = true;
    // Gone already is as good, so only a service that is left matters.
    if let Err(error) = crate::system::remove_service() {
        tracing::info!("service: {error:#}");
    }
    if let Some(main) = update::main_process() {
        update::end(main);
    }
    // All of them, not only the ones that are there now.
    for each in [Shell::Zsh, Shell::Bash, Shell::Fish] {
        if let Err(error) = shell::remove(each) {
            println!("Couldn't take the lines out of the {each} start files: {error}");
            clean = false;
        }
    }
    let root = paths::root();
    if !is_ours(&root) {
        return clean;
    }
    if let Err(error) = std::fs::remove_dir_all(&root) {
        println!("Couldn't remove {}: {error}", root.display());
        clean = false;
    }
    clean
}

/// `KR_HOME` can name any folder, so only one that looks like ours is deleted.
fn is_ours(root: &std::path::Path) -> bool {
    let home = std::env::home_dir();
    root.is_absolute()
        && root.parent().is_some()
        && home.as_deref() != Some(root)
        && (root.join("versions").is_dir() || root.join("update.lock").is_file())
}
