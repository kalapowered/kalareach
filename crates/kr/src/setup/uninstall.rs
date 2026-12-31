// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr uninstall`: after one question, the service, the lines and the folder are gone. Terminals
//! that are open keep running until they are closed.

use super::next::list;
use super::traces;
use crate::hub::client::Main;
use crate::hub::{FromMain, ToMain};
use crate::paths::{self, reason, shown};
use crate::start_files;
use crate::update::versions;
use crate::{hub, link, plugins};
use kr_wire::Got;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

pub fn run(args: &[String]) -> ExitCode {
    let code = uninstall(args);
    #[cfg(windows)]
    if args.is_empty() {
        super::windows::keep_window();
    }
    code
}

fn uninstall(args: &[String]) -> ExitCode {
    let yes = match args {
        [] => false,
        [flag] if flag == "--yes" => true,
        _ => {
            println!("kr uninstall         take KalaReach off this computer");
            println!("kr uninstall --yes   without asking");
            return ExitCode::FAILURE;
        }
    };
    if let Some(name) = hub::elsewhere() {
        println!(
            "KalaReach runs on {name}, which shares this home folder. Type kr uninstall there."
        );
        return ExitCode::FAILURE;
    }
    if !yes && !confirmed(windowless().len()) {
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
    if _lock.is_some() {
        leave_account();
    }
    if remove_all() {
        println!("KalaReach is removed. Open terminals keep running until you close them.");
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Off the account first, or its list keeps this computer for good. Best effort, so that no
/// uninstall hangs without a network.
fn leave_account() {
    if !paths::account().exists() {
        return;
    }
    // `kr stop` came before: only the main process can sign out, so it is on for this moment.
    let on = crate::system::switched_off() && crate::system::switch(true).is_ok();
    let said = Main::start().ok().and_then(|mut main| {
        main.wait_for(Some(Duration::from_secs(10))).ok()?;
        main.ask(&ToMain::SignOut).ok()
    });
    if on {
        let _ = crate::system::switch(false);
    }
    match said {
        Some(FromMain::Got { got: Got::Done }) => println!("Signed out."),
        // What it says after that is of phones that can still get in, and they can't.
        Some(FromMain::Got { got: Got::Text { text } }) => {
            println!("{}", text.lines().next().unwrap_or_default());
        }
        _ => println!("Your account may still list this computer. Remove it in the app."),
    }
}

/// The sessions that no window shows. Nobody could reach them afterwards. Their holders say so,
/// also when the main process can't start.
fn windowless() -> Vec<kr_hold::Conn> {
    let sockets = std::fs::read_dir(paths::sockets()).into_iter().flatten().flatten();
    sockets
        .filter_map(|entry| kr_hold::Conn::connect(&entry.path(), "uninstall", false).ok())
        .filter_map(|mut holder| {
            holder.info().is_ok_and(|info| !info.desk.window).then_some(holder)
        })
        .collect()
}

fn confirmed(hidden: usize) -> bool {
    if !std::io::stdin().is_terminal() {
        println!("Run `kr uninstall` in a terminal, or add --yes.");
        return false;
    }
    let ends = match hidden {
        0 => String::new(),
        1 => " One session without a window will end.".to_owned(),
        _ => format!(" {hidden} sessions without a window will end."),
    };
    // The question comes last, as a phone shows the line that asks.
    println!("Your phones won't connect any more.{ends}");
    print!("Remove KalaReach from this computer? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    matches!(answer.trim(), "y" | "Y" | "yes" | "Yes")
}

/// Takes everything off, as far as it can. Says what it couldn't remove.
pub fn remove_all() -> bool {
    // One that keeps dying is started again in a moment, and would make its folder anew. It leaves
    // at once where it finds itself switched off.
    let root = paths::root();
    let marked = root.is_dir()
        && is_ours(&root)
        && !crate::system::switched_off()
        && crate::system::switch(false).is_ok();
    let clean = remove_each();
    // What stays because it couldn't be removed is as it was.
    if marked {
        let _ = crate::system::switch(true);
    }
    clean
}

fn remove_each() -> bool {
    let mut clean = true;
    // Gone already is as good, so only a service that is left matters.
    if let Err(error) = crate::system::remove_service() {
        tracing::info!("service: {error:#}");
    }
    if !hub::ended() {
        println!("KalaReach didn't stop, so the rest stays. Log out and in, then try again.");
        return false;
    }
    // Looked at again now: nothing starts sessions any more.
    for mut holder in windowless() {
        if holder.close().is_err() {
            println!("A session without a window didn't end.");
            clean = false;
        }
    }
    let (left, silent) = start_files::remove();
    for (file, why) in &left {
        println!("Couldn't take KalaReach's lines out of {}: {}.", shown(file), reason(why));
    }
    if !silent.is_empty() {
        println!("Couldn't look for KalaReach's lines in the start files of {}.", list(&silent));
    }
    if !(left.is_empty() && silent.is_empty()) {
        println!("Delete them there yourself, from '# >>> KalaReach' to '# <<< KalaReach'.");
        clean = false;
    }
    let made = traces::read().unwrap_or_else(|error| {
        println!("Couldn't read what else KalaReach changed, so it stays: {}.", reason(&error));
        clean = false;
        String::new()
    });
    let root = paths::root();
    let program = paths::program_root();
    if is_ours(&root) {
        match remove_ours(&root) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                println!("Couldn't remove {}: {}.", shown(&root), reason(&error));
                clean = false;
            }
            _ => say_what_stays(),
        }
    }
    // Windows has the program in a folder of its own, under our name.
    if program != root
        && let Err(error) = remove_tree(&program)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        println!("Couldn't remove {}: {}.", shown(&program), reason(&error));
        clean = false;
    }
    #[cfg(windows)]
    if std::env::var_os("KR_HOME").is_none() {
        super::windows::unlist_app();
    }
    // What phones sent. Another `KR_HOME` shares the place, so only the real one takes it along.
    if std::env::var_os("KR_HOME").is_none() {
        let _ = std::fs::remove_dir_all(link::files_folder());
    }
    traces::undo(&made);
    if !clean {
        println!("The rest of KalaReach is removed.");
    }
    clean
}

/// Removes our folder, but not the plugin files that the person wrote into it.
fn remove_ours(root: &Path) -> std::io::Result<()> {
    // Where a link stands for our folder, the link goes and what it points at is left as it is.
    if std::fs::symlink_metadata(root)?.is_symlink() {
        // Except the mark of being off, which nothing could take away once the link is gone, and
        // an install there again would stay off.
        let _ = crate::system::switch(true);
        remove_tree(root)?;
        println!("{} was a link. The folder that it led to stays.", root.display());
        return Ok(());
    }
    let own = plugins::own_folder();
    if !std::fs::read_dir(&own).is_ok_and(|mut files| files.next().is_some()) {
        return remove_tree(root);
    }
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        // Also as "Plugins", which a Mac or Windows reads under either spelling.
        if entry.file_name().eq_ignore_ascii_case("plugins") {
            continue;
        }
        match entry.file_type()?.is_dir() {
            true => remove_tree(&entry.path())?,
            false => std::fs::remove_file(entry.path())?,
        }
    }
    println!("Your own plugin files stay in {}.", own.display());
    Ok(())
}

/// On a network drive some folders can't go before what runs from them has ended, and that is also
/// this program itself.
fn say_what_stays() {
    let stay: Vec<String> = [paths::run(), paths::versions(), paths::program_root().join("main")]
        .iter()
        .filter(|folder| folder.exists())
        .map(|folder| folder.display().to_string())
        .collect();
    if cfg!(unix) && !stay.is_empty() {
        println!("Once your terminals are closed, delete {}.", stay.join(" and "));
    }
}

#[cfg(windows)]
fn remove_tree(folder: &Path) -> std::io::Result<()> {
    super::windows::remove_tree(folder)
}

/// Removes a folder with all that can go. On a network drive what still runs, as in an open terminal,
/// can't: it stays under a name that starts with ".nfs" until it ends.
#[cfg(unix)]
fn remove_tree(folder: &Path) -> std::io::Result<()> {
    use std::io::ErrorKind::{DirectoryNotEmpty, NotFound, ResourceBusy};
    use std::os::unix::ffi::OsStrExt;
    match std::fs::remove_dir_all(folder) {
        Err(error) if matches!(error.kind(), DirectoryNotEmpty | ResourceBusy) => {}
        done => return done,
    }
    let mut kept = false;
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name().as_bytes().starts_with(b".nfs") {
            kept = true;
            continue;
        }
        let removed = match entry.file_type()?.is_dir() {
            true => remove_tree(&path),
            false => std::fs::remove_file(&path),
        };
        match removed {
            // A session that just ended has taken its files along.
            Err(error) if error.kind() != NotFound => return Err(error),
            _ => kept |= path.exists(),
        }
    }
    if kept { Ok(()) } else { std::fs::remove_dir(folder) }
}

/// `KR_HOME` can name any folder, so only one that setup marked is taken for ours.
pub fn is_ours(root: &Path) -> bool {
    let home = std::env::home_dir();
    root.is_absolute()
        && root.parent().is_some()
        && home.as_deref() != Some(root)
        && (home.is_some_and(|home| root == home.join(".kalareach")) || root.join("made").is_file())
}
