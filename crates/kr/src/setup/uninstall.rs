// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr uninstall`: after one question, the service, the lines and the folder are gone. Terminals
//! that are open keep running until they are closed.

use super::traces;
use crate::hub::client::Main;
use crate::hub::{FromMain, ToMain};
use crate::paths;
use crate::shell::{self, Shell};
use crate::update::{self, versions};
use kr_wire::Call;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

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
    let hidden = windowless();
    if !yes && !confirmed(hidden.len()) {
        println!("Nothing was removed.");
        return ExitCode::FAILURE;
    }
    let root = paths::root();
    // Only in a folder of ours: taking the lock makes a file there.
    let _lock = if root.is_dir() && is_ours(&root) {
        // The main process looks for updates as it starts, which takes a moment.
        match versions::wait_for_updates(Duration::from_secs(90)) {
            Ok(Some(lock)) => Some(lock),
            _ => {
                println!("KalaReach is updating. Try again in a minute.");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    close(hidden);
    if remove_all() {
        println!("KalaReach is removed. Open terminals keep running until you close them.");
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The sessions that no window shows. Nobody could reach them afterwards.
fn windowless() -> Vec<String> {
    let status = Main::start().and_then(|mut main| Ok(main.ask(&ToMain::Status)?));
    match status {
        Ok(FromMain::Status { status }) => status
            .sessions
            .into_iter()
            .filter(|listed| !listed.session.window)
            .map(|listed| listed.session.id)
            .collect(),
        _ => Vec::new(),
    }
}

fn close(sessions: Vec<String>) {
    for session in sessions {
        let call = ToMain::Call { call: Call::Close { session }, key: None };
        let _ = Main::connect().and_then(|mut main| main.ask(&call));
    }
}

fn confirmed(hidden: usize) -> bool {
    if !std::io::stdin().is_terminal() {
        println!("Run `kr uninstall` in a terminal, or add --yes.");
        return false;
    }
    let ends = match hidden {
        0 => String::new(),
        1 => " One session without a window ends.".to_owned(),
        _ => format!(" {hidden} sessions without a window end."),
    };
    print!("Remove KalaReach from this computer? Your phones can't connect any more.{ends} [y/N] ");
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
    if !ended() {
        println!("KalaReach's background part is still running. It ends when you log out.");
        clean = false;
    }
    // All of them, not only the ones that are there now.
    for each in Shell::ALL {
        if let Err(error) = shell::remove(each) {
            println!("Couldn't take the lines out of the {each} start files: {error}");
            clean = false;
        }
    }
    let made = traces::read();
    let root = paths::root();
    #[cfg(unix)]
    let remove_tree = std::fs::remove_dir_all::<&Path>;
    #[cfg(windows)]
    let remove_tree = super::windows::remove_tree;
    if is_ours(&root)
        && let Err(error) = remove_tree(&root)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        println!("Couldn't remove {}: {error}", root.display());
        clean = false;
    }
    traces::undo(&made);
    clean
}

/// Waits a moment until no main process holds its lock.
fn ended() -> bool {
    let Ok(lock) = std::fs::File::open(paths::main_lock()) else { return true };
    for _ in 0..50 {
        if lock.try_lock().is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// `KR_HOME` can name any folder, so only one that is ours is deleted.
fn is_ours(root: &Path) -> bool {
    let home = std::env::home_dir();
    root.is_absolute()
        && root.parent().is_some()
        && home.as_deref() != Some(root)
        && (home.is_some_and(|home| root == home.join(".kalareach"))
            || root.join("versions").is_dir())
}
