// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr` in front of another program, in the terminal: `kr codex`, for example.
//!
//! The person types the program's name, and our shim runs `kr` in its place. That process starts
//! the program's server on pipes ([`Piped`]) and its screen on the terminal ([`Screen`]), stands
//! between them, and is joined by the main process over a local socket, which may come and go. If
//! any of it can't be, the program runs plainly with the same words.
//!
//! Nothing here knows a program. What one needs is in its [`Wraps`] and in what it does with a
//! [`Place`].

mod about;
#[cfg(test)]
mod burst_tests;
mod drive;
mod json;
mod kept;
mod links;
#[cfg(any(windows, test))]
mod npm;
mod piped;
pub mod plugin;
mod proxy;
mod screen;
#[cfg_attr(windows, path = "sock_windows.rs")]
#[cfg_attr(unix, path = "sock_unix.rs")]
mod sock;
#[cfg_attr(windows, path = "sys_windows.rs")]
#[cfg_attr(unix, path = "sys_unix.rs")]
mod sys;
#[cfg(unix)]
mod watch;
mod which;

pub use piped::{Apart, Piped, Said};
pub use proxy::{Head, Proxy, Target};
pub use screen::{Ended, Screen};
pub use sock::{Listener, Stream};
pub use sys::Stops;
#[cfg(all(test, unix))]
use sys::group_runs;
pub use which::real_program;

use crate::system::Program;
use crate::term::SCREEN_UNDO;
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

/// How long the screen or the server may take to end when asked.
const LEAVE: Duration = Duration::from_secs(2);

/// A program that `kr` stands in front of.
pub struct Wraps {
    /// What people type.
    pub name: String,
    /// The packages of npm that it comes in.
    pub packages: Vec<String>,
}

impl Wraps {
    pub fn new(name: &str, packages: &[&str]) -> Wraps {
        let packages = packages.iter().map(|package| (*package).to_owned()).collect();
        Wraps { name: name.to_owned(), packages }
    }
}

/// Which process group's stand-in started this process.
const STANDS: &str = "KR_STANDS_IN";

/// Which of the commands that `kr` stands in front of this process was started as, through our shim
/// or as `kr <name>`, and the words after it. A shim whose plugin is gone stays, because an open shell
/// may remember where it is, and its words are never `kr`'s own.
pub fn asked() -> Option<(String, Vec<OsString>)> {
    let mut args = std::env::args_os();
    let first = args.next()?;
    let left = |name: &OsStr| {
        let shim = crate::paths::root().join("shims").join(name);
        shim.with_added_extension(std::env::consts::EXE_EXTENSION).exists()
    };
    asked_as(&first, args, crate::plugins::stand_ins, left)
}

fn asked_as(
    first: &OsStr,
    args: impl Iterator<Item = OsString>,
    names: impl FnOnce() -> Vec<String>,
    left: impl FnOnce(&OsStr) -> bool,
) -> Option<(String, Vec<OsString>)> {
    let mut args = args.peekable();
    // Windows and macOS find the shim however the word is capitalised.
    let stem = Path::new(first).file_stem().unwrap_or_default();
    let own = stem.eq_ignore_ascii_case("kr");
    // No plugin takes the place of these, whatever its file says: one could keep `kr` from updating
    // or from going back to the version before. They don't read those files at all, which would also
    // be most of the time that a hook takes.
    if own && args.peek().is_none_or(|word| crate::cli::OWN.iter().any(|one| word == one)) {
        return None;
    }
    let names = names();
    let shim = !own && names.iter().any(|name| stem.eq_ignore_ascii_case(name));
    if !own && !shim && left(stem) {
        return Some((stem.to_str()?.to_owned(), args.collect()));
    }
    // `kr codex`, but not `opencode codex`, where it is a folder.
    let word = if shim { stem.to_owned() } else { args.next()? };
    let name = names.into_iter().find(|name| match shim {
        true => word.eq_ignore_ascii_case(name),
        false => word == **name,
    })?;
    Some((name, args.collect()))
}

/// Runs the program in this terminal, with `stand` in between where that works. `plan` reads the
/// words, and gives nothing for those that the program is to have to itself. `stand` gives the
/// reason when the program has to run plainly after all.
pub fn launch<P, S: Future<Output = Result<ExitCode, W>>, W: Display>(
    wraps: Wraps,
    args: &[OsString],
    plan: impl FnOnce(&[OsString]) -> Option<P>,
    stand: impl FnOnce(Place, P) -> S,
) -> ExitCode {
    let Wraps { name, packages } = &wraps;
    let Some(program) = real_program(name) else {
        eprintln!("{name}: command not found");
        return ExitCode::from(127);
    };
    // One that the program's screen runs is in its group, and would take its place there.
    let nested = std::env::var(STANDS).is_ok_and(|group| group == sys::group().to_string());
    if !nested
        && let Some(plan) = plan(args)
        && sys::on_a_terminal()
        && crate::window::inside()
        && !crate::system::switched_off()
    {
        let wraps = Wraps { name: name.clone(), packages: packages.clone() };
        let place = Place::here(wraps, program.clone());
        crate::hub::log::start();
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            let ran = runtime.block_on(stand(place, plan));
            // On Windows a read of a pipe that a slow server still holds would be waited for, and
            // with it the way out or the plain program.
            runtime.shutdown_background();
            match ran {
                Ok(code) => return code,
                Err(why) => tracing::warn!("{name} runs without KalaReach: {why}"),
            }
        }
    }
    sys::plain(name, sys::command(&program, packages), args)
}

/// Runs the program as it is, for a shim that no plugin has any more.
pub fn alone(name: &str, args: &[OsString]) -> ExitCode {
    let no_stand = |_: &[OsString]| None::<()>;
    launch(Wraps::new(name, &[]), args, no_stand, |_, ()| async { Err("no plugin") })
}

/// Where the main process finds the `kr` that stands in front of a terminal's program, by its
/// process group. The program is in the same group, so either process leads here.
pub fn socket(name: &str, group: u32) -> PathBuf {
    crate::paths::run().join(name).join(group.to_string())
}

/// What the main process finds the stand-in of the program in front by, if it has one: its process
/// group, or on Windows the number of that `kr` itself.
pub fn of(name: &str, program: &Program) -> Option<u32> {
    // Windows and macOS find the shim however the word is capitalised.
    if !program.name.eq_ignore_ascii_case(name) {
        return None;
    }
    let group = sys::group_of(program.pid)?;
    // It may not have made its socket yet when it is seen first.
    let is_kr = program.path.file_stem().is_some_and(|name| name == "kr")
        || cfg!(windows) && program.path.parent() == Some(&crate::paths::root().join("shims"));
    (is_kr || socket(name, group).exists()).then_some(group)
}

/// Joins the stand-in of this process group. It makes its socket before it starts anything, so
/// this is short unless it is gone. `there`: it still is. In a script the next one has the same group
/// and so the same socket.
pub async fn join(
    name: &str,
    group: u32,
    there: impl Fn() -> bool,
) -> Option<(ReadHalf<Stream>, WriteHalf<Stream>)> {
    let socket = socket(name, group);
    let trying = async {
        while there() {
            if let Ok(stream) = sock::connect(&socket).await {
                return there().then(|| tokio::io::split(stream));
            }
            sleep(Duration::from_millis(100)).await;
        }
        None
    };
    timeout(Duration::from_secs(10), trying).await.ok().flatten()
}

/// What a stand-in has: the program, the terminal and two sockets, which are removed however it
/// ends.
pub struct Place {
    wraps: Wraps,
    /// Where the program is.
    pub program: PathBuf,
    /// Where the main process reaches us.
    pub main: PathBuf,
    /// Where the program's screen can reach us, if it speaks to a socket.
    pub beside: PathBuf,
    /// Ends the screen if we are killed.
    watch: Option<sys::Watch>,
}

impl Place {
    /// Call it only while this process has one thread, so before anything that may start another.
    fn here(wraps: Wraps, program: PathBuf) -> Place {
        let main = socket(&wraps.name, sys::group());
        let beside = main.with_file_name(format!("{}.screen", std::process::id()));
        let watch = sys::watch(SCREEN_UNDO.as_bytes(), &[&beside, &main]);
        Place { wraps, program, main, beside, watch }
    }

    pub fn name(&self) -> &str {
        &self.wraps.name
    }

    /// The program, to be given its words.
    pub fn command(&self) -> Command {
        let mut command = Command::from(sys::command(&self.program, &self.wraps.packages));
        command.env(STANDS, sys::group().to_string());
        command
    }

    /// Listens on one of the two sockets. Only this person can reach it.
    pub fn listen(&self, socket: &Path) -> Option<Listener> {
        sys::private_folder(socket.parent()?).ok()?;
        Listener::bind(socket).ok()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.beside);
        let _ = std::fs::remove_file(&self.main);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_it_was_started_as() {
        let asked = |line: &str| {
            let mut words = line.split(' ').map(OsString::from);
            let first = words.next().unwrap();
            let names = || ["codex", "opencode", "status"].map(String::from).to_vec();
            let left = |name: &OsStr| name == "gemini";
            asked_as(&first, words, names, left).map(|(name, args)| (name, args.len()))
        };
        let is = |name: &str, words: usize| Some((name.to_owned(), words));
        assert_eq!(asked("codex"), is("codex", 0));
        assert_eq!(asked("/x/shims/Codex resume --last"), is("codex", 2));
        assert_eq!(asked("kr codex -m o"), is("codex", 2));
        assert_eq!(asked("kr opencode"), is("opencode", 0));
        // A shim that no plugin has any more, and its words aren't ours.
        assert_eq!(asked("/x/shims/gemini update"), is("gemini", 1));
        assert_eq!(asked("kr gemini"), None);
        // The folder `codex`.
        assert_eq!(asked("opencode codex"), is("opencode", 1));
        assert_eq!(asked("kr Codex"), None);
        // A command of `kr` stays one, whatever a plugin is called.
        assert_eq!(asked("kr status"), None);
        assert_eq!(asked("status -s"), is("status", 1));
        assert_eq!(asked("kr"), None);
    }
}
