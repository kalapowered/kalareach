// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr setup`: puts this program in `~/.kalareach`, starts it at login and now, and shows the code
//! that a phone pairs with.

use super::{interrupt, next, traces, uninstall};
use crate::agents::apps;
use crate::hub;
use crate::paths;
use crate::plugins;
use crate::shell;
use crate::shells::Shell;
use crate::update::{self, VERSION, manifest, state, versions};
use anyhow::Context;
use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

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
    // `KR_HOME` can name any folder. One with other things in it isn't taken over.
    let root = paths::root();
    let taken = std::fs::read_dir(&root).is_ok_and(|mut entries| entries.next().is_some());
    if taken && !uninstall::is_ours(&root) {
        return failed("KR_HOME names a folder with other things in it. Name an empty one.");
    }
    // Whatever is started by its path or reads one from a start file needs it as text.
    if root.to_str().is_none() {
        return failed("the name of your home folder isn't in UTF-8, and KalaReach needs that.");
    }
    if let Some(name) = hub::elsewhere() {
        return failed(&format!("it runs on {name}, which shares this home folder."));
    }
    interrupt::hold();
    let existed = root.exists();
    // The main process looks for updates as it starts, which takes a moment.
    let lock = match versions::wait_for_updates(Duration::from_secs(90)) {
        Ok(Some(lock)) => lock,
        // Whoever has the lock is at work in the folder, so nothing is removed.
        Ok(None) => return failed("KalaReach is updating. Try again in a minute."),
        Err(error) => {
            return failed(&format!("Couldn't write to {}: {error}.", shown(&root)));
        }
    };
    // Looked at with the lock: two installs at once must not both think they are the first.
    // Nothing of ours of any value is there then, so a failure may take the folder away again.
    let fresh = !paths::versions().is_dir() && !paths::machine_key().exists();
    let undo = || {
        if fresh {
            uninstall::remove_all();
            if !existed {
                let _ = std::fs::remove_dir_all(paths::root());
            }
        }
    };
    if let Err(error) = traces::mark() {
        return failed(&format!("Couldn't write to {}: {error}.", shown(&root)));
    }
    // The installer says so when it took a test version only because there is no stable one yet.
    let chosen = test && std::env::var_os("KR_TEST_FOR_NOW").is_none();
    let installed = match place(test, chosen) {
        Ok(installed) if !interrupt::asked() => installed,
        result => {
            // Nothing half done stays behind. An installation that was there keeps running.
            undo();
            return match result {
                Ok(_) => failed("Stopped."),
                Err(error) => failed(&format!("{error:#}")),
            };
        }
    };
    let missing = traces::missing();
    let lines = add_lines();
    traces::note_made(&missing);
    #[cfg(windows)]
    if std::env::var_os("KR_HOME").is_none()
        && let Err(error) = super::windows::list_app(&installed)
    {
        println!("Couldn't list KalaReach under Settings > Apps: {error}");
    }

    let folder = paths::program_root();
    println!("KalaReach {installed} is installed in {}. Its command is kr.", shown(&folder));
    println!("To remove it: kr uninstall");
    note_search_path();
    start();
    traces::note_made(&missing);
    if interrupt::asked() {
        undo();
        return failed("Stopped.");
    }
    interrupt::release();
    drop(lock);
    let found = programs();
    if !found.is_empty() {
        println!("Your phone can start {} here.", next::list(&found));
    }
    // The terminal that the install line was typed into is the one a phone's first window opens in,
    // also before the person opens another window of it.
    crate::system::remember_terminal();
    interrupt::hold_ctrl_c();
    // A phone can't be added while it is off, and that was said already.
    if !crate::system::switched_off() {
        pair();
    }
    // The last thing on the screen, also when nobody paired.
    next::say(fresh, &lines);
    ExitCode::SUCCESS
}

fn failed(why: &str) -> ExitCode {
    println!("KalaReach wasn't installed: {why}");
    ExitCode::FAILURE
}

/// Copies this program in and points `bin/kr` to it. Returns the version that is installed now,
/// which is a newer one if there was one.
fn place(test: bool, chosen: bool) -> anyhow::Result<String> {
    paths_are_private()?;
    let before = versions::installed().filter(|installed| versions::program(installed).exists());
    // What was asked for counts also where the version that is there stays.
    let take_channel = |state: &mut state::State| {
        state.test |= test;
        state.chosen |= chosen;
    };
    // A build from source is what somebody wants to have now, whatever its number says.
    if let Some(installed) = &before
        && update::RELEASED
        && manifest::is_newer(installed, VERSION)
    {
        state::change(take_channel)?;
        return Ok(installed.clone());
    }
    let this = std::env::current_exe()?;
    let program = std::fs::read(&this).context("Couldn't read the program")?;
    let same = std::fs::read(versions::program(VERSION)).ok() == Some(program);
    // What takes over from an installation has to pass the same test as an update first, also
    // where it has the number of what is there.
    if let Some(before) = &before
        && (before != VERSION || !same)
    {
        update::check(&this, VERSION).with_context(|| format!("You keep version {before}"))?;
    }
    // The same program stays as it is: what runs from it starts new sessions with it.
    if !same {
        versions::add(VERSION, &this).context("Couldn't copy the program")?;
    }
    state::change(|state| {
        take_channel(state);
        // Somebody installs it on purpose, so it gets another chance.
        state.failed = None;
        state.bad.retain(|version| version != VERSION);
        // One of this version or of the installed one still says what to go back to.
        state.trial = state
            .trial
            .take()
            .filter(|trial| trial.version == VERSION || Some(&trial.version) == before.as_ref());
    })?;
    // The one that worked stays as the one to go back to.
    if let Some(before) = before
        && before != VERSION
    {
        update::put_on_trial(VERSION, &before)?;
    }
    versions::point_to(VERSION).context("Couldn't set up the kr command")?;
    Ok(VERSION.to_owned())
}

/// Has every new terminal join, in each shell that the person has. Returns the shells that have
/// the lines now.
fn add_lines() -> Vec<shell::Start> {
    #[cfg(windows)]
    match super::windows::add_to_path() {
        Ok(added) => {
            if added {
                traces::note_path();
            }
        }
        Err(error) => println!("Couldn't add kr to your PATH: {error}"),
    }
    // Also the one that the person is in, however little they have set it up.
    let (mut wanted, silent) = shell::wanted(next::current().shell.as_ref());
    for name in silent {
        let why = format!("KalaReach couldn't tell which start files {name} has");
        println!("{}", shell::without(&Shell::reading(&name), &why));
    }
    wanted.retain(|start| match start.add() {
        Ok(()) => true,
        // A start file that another tool keeps read-only is no reason to give up.
        Err(why) => {
            println!("{why}");
            false
        }
    });
    wanted
}

/// Where the main process looks for installed programs: this PATH, without the folder of our own
/// stand-ins. A service's PATH is short, and the shells write theirs only at a first prompt.
fn note_search_path() {
    let Some(path) = std::env::var_os("PATH") else { return };
    let shims = paths::root().join("shims");
    let folders = std::env::split_paths(&path).filter(|folder| *folder != shims);
    let Ok(found) = std::env::join_paths(folders) else { return };
    let _ = std::fs::write(paths::root().join("path"), found.as_encoded_bytes());
}

fn paths_are_private() -> anyhow::Result<()> {
    let root = paths::root();
    crate::system::private_folder(&root)
        .with_context(|| format!("Couldn't make {}.", shown(&root)))?;
    // One that was there before may be open to others.
    crate::system::make_private(&root)?;
    Ok(())
}

/// In WSL it is Windows that starts it, elsewhere the person's systemd.
#[cfg(target_os = "linux")]
fn starts_by_itself() -> bool {
    match crate::system::wsl_distro() {
        Some(_) => crate::system::wsl_starts_at_sign_in(),
        None => crate::system::starts_at_login(),
    }
}

/// Starts it now and at every login. A failure isn't the end: the next `kr` starts it.
fn start() {
    let lingered = traces::lingers();
    let started = crate::system::install_service().and_then(|()| crate::system::ensure_main());
    if !lingered && traces::lingers() {
        traces::note_linger();
    }
    // One that was running already moves to the installed version.
    if let Some(main) = update::main_process() {
        update::ask(main);
    }
    match started {
        // Installing again doesn't switch it on.
        Ok(()) if crate::system::switched_off() => println!("{}", crate::system::OFF),
        #[cfg(target_os = "linux")]
        Ok(())
            if crate::system::wsl_distro().is_some() && !crate::system::wsl_windows_programs() =>
        {
            println!(
                "It runs only while a WSL window is open, as /etc/wsl.conf turns Windows programs off."
            )
        }
        // Alpine, a container and others without the person's systemd.
        #[cfg(target_os = "linux")]
        Ok(()) if !starts_by_itself() => {
            println!("It runs now. After a restart of this computer, type kr to start it again.")
        }
        Ok(()) => println!("It runs now and starts by itself when you log in."),
        Err(error) => println!("It isn't running yet: {error:#}"),
    }
    // Where the person may not keep their services after logout, a server drops off the phone. In
    // WSL there is no logout: it is held open while a phone can get in.
    #[cfg(target_os = "linux")]
    if let Some(user) = kr_hold::user()
        && crate::system::wsl_distro().is_none()
        && !traces::lingers()
        && crate::system::starts_at_login()
    {
        println!(
            "When you log out, your phone can't reach this computer any more. To change that:\n  \
             sudo loginctl enable-linger {}",
            user.name.to_string_lossy()
        );
    }
}

/// The programs that the phone gets a button for.
fn programs() -> Vec<String> {
    // As the phone's buttons are found: by their names on any system, such as `claude.exe`.
    let here = |command: &String| apps::program(command).is_some();
    plugins::all()
        .iter()
        .filter(|app| app.program.agent && app.program.commands.iter().any(here))
        .map(|app| app.name.clone())
        .collect()
}

/// Shows the code for the phone, which waits until a phone has used it.
fn pair() {
    let mut pair = std::process::Command::new(paths::bin());
    // Sign in or skip, and then the code.
    pair.args(["sign-in", "--setup"]);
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
        // Also when nobody can say: it is a fresh install then.
        if !crate::cli::status::fetch().is_ok_and(|status| !status.phones.is_empty()) {
            println!("{}", crate::link::get_the_app());
        }
    }
}

/// With `~` for the home folder, as people write it.
fn shown(path: &std::path::Path) -> String {
    let home = std::env::home_dir().unwrap_or_default();
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// `sudo` keeps the person's home folder, and what root made there would not be theirs.
pub fn under_sudo() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: a plain system call.
        let root = unsafe { libc::geteuid() } == 0;
        let home = std::env::home_dir().and_then(|home| home.metadata().ok());
        root && home.is_some_and(|home| home.uid() != 0)
    }
    #[cfg(windows)]
    false
}
