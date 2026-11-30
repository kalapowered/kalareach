//! What the command tests launch `kr` from.
//!
//! Three of these suites run the command as a real process on a real terminal, and all three need
//! the same thing: the command binaries somewhere the operating system will let a launched process
//! run them from.

// Each test binary compiles this module on its own and uses the part of it that it needs, so a
// helper another binary uses is dead code from this one's point of view.
#![allow(dead_code)]

pub mod close_plants;
pub mod terminal;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
#[cfg(unix)]
use std::time::Duration;

/// What every one of these directories is called, before what tells one run's from every other's.
const PREFIX: &str = "kalareach-command-tests-";

/// The command binaries, on the internal disk.
///
/// The build directory is on the external volume this workspace lives on, and a process a test
/// launches is its own privacy identity to the operating system: a binary run from there makes
/// macOS ask whether it may read that volume, and the launch waits on the answer. Nothing a test
/// waits for arrives while that is on screen. So the binaries are copied to a directory the
/// operating system does not guard, and every test launches them from there. Both are copied
/// together and keep their names, because `kr` looks for its restoration guard beside itself.
///
/// The directory belongs to this run alone, and it goes when this run does. Half a gigabyte of
/// copied binaries left behind by every run of every one of these suites is what filled a build
/// machine's temporary filesystem, and a directory nobody owns any more is nobody's to remove.
/// What owns this one is the process that made it, for exactly as long as it is running: the
/// process holds a lock on a file in the directory, and the system lets the lock go when the process
/// ends, however it ends.
///
/// On Unix the directory is named once, with every link in it resolved, because a test compares
/// these paths with what the system says about a process started from them. macOS reaches the
/// per-user temporary directory through `/var`, a link to `/private/var`, and names a program run
/// from `/var/...` as `/private/var/...` in the image the program reads about itself. A command
/// builds the path of a program it starts beside itself from that image, so the process it starts
/// is listed under the resolved form, never with the link left in. On Windows a program reads its
/// image as it always has, so the directory stays as the system gave it.
pub fn command_binaries() -> &'static Path {
    static COPIED: OnceLock<PathBuf> = OnceLock::new();
    COPIED.get_or_init(|| {
        let temporary = std::env::temp_dir();
        #[cfg(unix)]
        let temporary = std::fs::canonicalize(&temporary)
            .expect("the temporary directory is there and resolves");
        let root = temporary.join(this_runs_name());
        make_this_runs_directory(&root);
        take_it_away_when_this_run_ends(&root);
        // After this run's own directory exists, because a directory this run certainly made is
        // what says which user the sweep may act for.
        #[cfg(unix)]
        remove_what_earlier_runs_left(&temporary, &root);
        for source in [
            Path::new(env!("CARGO_BIN_EXE_kr")),
            Path::new(env!("CARGO_BIN_EXE_kr-attach-guard")),
        ] {
            let name = source.file_name().expect("the binary has a name");
            // Run once, here, where nothing is being timed. The operating system checks each newly
            // written executable on its first run, and that check takes seconds where the run
            // itself takes milliseconds. A test that paid it inside a wait would be measuring the
            // check.
            kr_ipc::testing::place_and_start_once(source, &root.join(name), &["--version"]);
        }
        root
    })
}

/// What this run calls its directory: the suite, the process, and a token of this run's own.
///
/// The token keeps a later run from wanting an earlier run's name. A process number comes round
/// again: the operating system gives it to a later process, which would then want a name an earlier
/// one had already used, and a name two runs can both want is a name one of them can take away from
/// the other. The token is the time the name is made, in nanoseconds on the system clock every
/// platform has, and a value the standard library draws for this process from the operating system.
/// Neither is certain to differ between two runs: a clock can tick more coarsely than a nanosecond
/// or be set back, and a drawn value can repeat. Both repeating along with the process number is
/// too unlikely to plan for, and even then nothing is shared: `create_dir` refuses a name that is
/// already there, and the test that asked for the directory fails.
///
/// The number stays in the name as the process that made it knows it, and the suite's name stays in it
/// because a person looking at a temporary directory should be able to see which test made what. The
/// sweep below reads the form of the name and nothing it says: a number is a process only in the
/// process namespace it was taken in, and the temporary directory may be shared by runs in others.
fn this_runs_name() -> String {
    use std::hash::{BuildHasher, Hasher};

    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let drawn = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    format!(
        "{PREFIX}{}-{}-{:x}{drawn:016x}",
        env!("CARGO_CRATE_NAME"),
        std::process::id(),
        started.as_nanos(),
    )
}

/// A shell function that ends every process running a program from inside the directory it is
/// given, and returns when none is left.
///
/// What a run launches from its directory is its own: the directory's name carries a token no other
/// run has. The processes are asked to end, given up to ten seconds to, and then killed. A worker
/// is detached from the test that had its session made and from the daemon that started it, so
/// nothing ends it but a session's closure, and a run that ended before its sessions were closed
/// leaves it running its shell until the machine restarts.
///
/// A process runs a program from inside the directory when the command `ps` lists for it begins
/// with the directory's path and a slash. The whole command is compared, so a path with spaces in
/// it matches as any other does, and the directory reaches `awk` through the environment, which
/// reads no escape sequence in it. What is killed is listed again just before it is, so a number
/// that was a worker's and has been given to another process in the meantime is not signalled for
/// a list that is older than the signal.
const END_WHAT_RUNS_FROM: &str = r#"
running_from() {
  /bin/ps axww -o pid=,command= | KR_DIR="$1" /usr/bin/awk '
    BEGIN { dir = ENVIRON["KR_DIR"] "/" }
    { pid = $1; sub(/^ *[0-9]+ +/, ""); if (index($0, dir) == 1) print pid }'
}
end_what_runs_from() {
  pids=$(running_from "$1")
  [ -n "$pids" ] || return 0
  kill $pids 2>/dev/null
  tries=0
  while [ "$tries" -lt 100 ]; do
    pids=$(running_from "$1")
    [ -n "$pids" ] || return 0
    tries=$((tries + 1))
    sleep 0.1
  done
  pids=$(running_from "$1")
  [ -z "$pids" ] || kill -9 $pids 2>/dev/null
  return 0
}
"#;

/// The file in a run's directory whose lock says that the run is going.
///
/// The file is a name for the lock and holds nothing. The run opens it and takes an exclusive lock on
/// the open file, and the lock goes with the open file, which goes with the process: a run that is
/// killed lets it go as one that ends in order does. Any other process that opens the file is told by
/// the system whether the lock is held, in whichever process namespace it runs, which a process
/// number cannot tell it: a number is a process only in the namespace it was taken in.
#[cfg(unix)]
pub const ALIVE: &str = ".alive";

/// What the lock file is called while it is being made, before it holds its lock.
#[cfg(unix)]
const MAKING: &str = ".alive-making";

/// Makes `root`, the directory of this run, and keeps it marked as going for as long as this process
/// lives.
fn make_this_runs_directory(root: &Path) {
    #[cfg(unix)]
    {
        static GOING: Mutex<Vec<std::fs::File>> = Mutex::new(Vec::new());

        let alive = make_directory_of_a_run_that_is_going(root)
            .expect("a directory of this run's own for the command binaries");
        GOING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(alive);
    }
    #[cfg(windows)]
    std::fs::create_dir(root).expect("a directory of this run's own for the command binaries");
}

/// Makes `root` as the directory of a run that is going, and returns the open file whose lock says
/// so: the run goes for as long as the lock is held, and has ended once it is let go with `unlock` or
/// the process that holds the file ends. Dropping the file only closes this handle, and a program
/// started meanwhile can keep a copy of the file, and so the lock, until its exec.
///
/// The lock is taken before the file has the name the sweep looks for. A sweep takes a directory with
/// no such file to be one it cannot judge, so it finds either no file or a lock that is held, and
/// never a file that is there and free while the run is still making its directory. The lock stays
/// with the open file through the rename.
///
/// # Errors
///
/// Returns why the directory, the file or its lock could not be made. A name that is already there
/// is refused, so that no run takes another's directory.
#[cfg(unix)]
pub fn make_directory_of_a_run_that_is_going(root: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir(root)?;
    let making = root.join(MAKING);
    let alive = std::fs::File::create_new(&making)?;
    alive.try_lock()?;
    std::fs::rename(&making, root.join(ALIVE))?;
    Ok(alive)
}

/// Starts the watcher of `root`, and returns the end of the pipe it reads: when that end closes, the
/// watcher ends what runs from `root` and removes it.
///
/// It is in a process group of its own, so that a harness that ends a run by ending the group it
/// started does not end the watcher with it.
#[cfg(unix)]
pub fn watch(root: &Path) -> Option<std::process::ChildStdin> {
    let mut command = std::process::Command::new("sh");
    command
        .arg("-c")
        .arg(format!(
            "{END_WHAT_RUNS_FROM}\ncat >/dev/null && end_what_runs_from \"${{1:?}}\" && rm -rf -- \"${{1:?}}\""
        ))
        .arg("sh")
        .arg(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    {
        use std::os::unix::process::CommandExt as _;

        command.process_group(0);
    }
    command.spawn().ok()?.stdin.take()
}

/// Starts the watcher of `root`, and returns the end of the pipe it reads: when that end closes, the
/// watcher removes `root`.
///
/// The watcher is the command interpreter of the system directory, which every Windows has: it runs
/// `sort`, which reads its input to the end and writes nothing, and then, only if that ended well,
/// removes the directory. A POSIX shell is not one every Windows machine has on its search path, and
/// a run whose watcher does not start leaves its directory in the temporary directory for good.
///
/// The interpreter starts with none of the start-up commands of the machine or its account (`/d`)
/// and with delayed expansion off (`/v:off`), which the machine's settings could otherwise turn on,
/// and the path reaches it in the environment, quoted, so that no character in it is read as part
/// of the command. It starts in the system directory, which is where `sort` is, and runs that file
/// by its own name there (`.\sort.exe`), so that neither the search path nor a setting about the
/// current directory decides which program that is. What still runs from `root` when the run ends
/// keeps its file, and the directory with it. The watcher has a process group of its own and no
/// window.
#[cfg(windows)]
pub fn watch(root: &Path) -> Option<std::process::ChildStdin> {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let system = Path::new(&std::env::var_os("SystemRoot")?).join("System32");
    let mut command = std::process::Command::new(system.join("cmd.exe"));
    command
        .raw_arg("/d /v:off /c .\\sort.exe >nul && rmdir /s /q \"%KR_WATCHED_DIRECTORY%\"")
        .current_dir(&system)
        .env("KR_WATCHED_DIRECTORY", root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    command.spawn().ok()?.stdin.take()
}

/// Arranges for `root` to be taken away when this process ends, however it ends.
///
/// A run cannot remove its own directory on the way out: it is launching binaries out of it until
/// it ends, the harness that runs these tests ends the process itself rather than returning
/// through anything this module could hook, and a run that is killed reaches no ending of its own
/// at all. So the ending is watched from outside. A small process is started that reads from a
/// pipe this one holds the other end of and does nothing else; when this process ends, every
/// descriptor it held closes, the read reaches its end, and the directory goes. That is true of
/// every way a process can end, including being killed, and it does not depend on recognising this
/// process afterwards by a number that may by then belong to something else.
///
/// On Unix, what still runs from the directory goes first, because it is a worker the run started:
/// see [`END_WHAT_RUNS_FROM`]. On Windows what still runs from it keeps its file, and the directory
/// with it.
///
/// The end this run holds is kept for the life of the process on purpose, and every end this
/// process ever holds is kept: dropping one would be telling its watcher to remove a directory
/// these tests are still launching binaries from.
///
/// The removal follows the read rather than merely coming after it. A shell that could not run the
/// read at all, or whose read was ended by a signal, has learned nothing about this process, and a
/// watcher that has learned nothing leaves the directory, for a later run to answer for on Unix and
/// for good on Windows. On Unix the path it is given has to be there and has to say something: a
/// removal is never asked for with an empty or missing path, and the shell refuses to run one
/// rather than working out what that would mean. On Windows the path is in the environment, and an
/// unset one is not removed.
///
/// The watcher is a POSIX shell found on `PATH` on Unix and the system directory's command
/// interpreter on Windows, so a machine keeps no run's directory for want of a program on its search
/// path. A watcher that did not start is only a watcher that did not: on Unix the sweep below answers
/// for the run.
fn take_it_away_when_this_run_ends(root: &Path) {
    static HELD: Mutex<Vec<std::process::ChildStdin>> = Mutex::new(Vec::new());

    // Nothing to do about a watcher that did not start. On Unix the sweep below is what answers for
    // a run whose ending nothing watched.
    if let Some(end) = watch(root) {
        HELD.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(end);
    }
}

/// Removes what runs whose ending nothing watched left behind in `temporary`, given `ours`, the
/// directory this run made.
///
/// Only names of the form above are considered, and nothing else in the temporary directory is
/// touched. That is what makes this safe to do while other runs are going on: a name carrying a
/// run's token belongs to the one run whose `create_dir` made it, so a directory found under one
/// either belongs to a run that is still going - and is left alone - or to one that has ended. The
/// directories that earlier versions of these suites left under a name of a process number alone
/// are not this sweep's to judge, because a number comes round again and a name two runs can both
/// want is one this could take from under a living run.
///
/// Two things are established before anything is removed.
///
/// * It is a directory, read without following a symbolic link, and the user who owns it is the
///   user who owns `ours` - which is a directory this process made, so that user is this
///   process's. This also settles what a shared temporary directory's sticky bit would leave
///   half-done.
/// * The run has ended: this process takes the lock the run kept on [`ALIVE`] in its directory. A
///   directory with no such file, or one that cannot be opened, is not one this can judge and is
///   left, and so is one whose lock is held, or whose lock cannot be asked about, which is read as
///   the run going. The question is not put to the process number in the name. A number answers for
///   the process table of the namespace that asks, and a run in another process namespace, which
///   shares this temporary directory, has a number that this one's table does not hold while it
///   goes. The lock is the system's own record of the open file, the same in every namespace.
///
/// Unix only. Both questions are Unix ones, an owner's user number and a file lock, and their Windows
/// counterparts are calls into the operating system that this crate's tests do not make.
#[cfg(unix)]
pub fn remove_what_earlier_runs_left(temporary: &Path, ours: &Path) {
    use std::os::unix::fs::MetadataExt;

    let Ok(us) = std::fs::metadata(ours) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(temporary) else {
        return;
    };
    for entry in entries.flatten() {
        // Never the one this run is about to launch binaries out of.
        if entry.path() == ours {
            continue;
        }
        if !entry.file_name().to_str().is_some_and(is_one_of_ours) {
            continue;
        }
        let Ok(about) = entry.metadata() else {
            continue;
        };
        if !about.is_dir() || about.uid() != us.uid() {
            continue;
        }
        let Some(lock) = take_the_lock_of_a_run_that_has_ended(&entry.path()) else {
            continue;
        };
        // What an ended run launched is its own, and a worker among it outlives the run that
        // started it. The lock is held until the directory is gone, so that no other sweep takes
        // the same directory meanwhile.
        end_what_runs_from(&entry.path());
        let _ = std::fs::remove_dir_all(entry.path());
        drop(lock);
    }
}

/// Whether `name` is one of the directories this module makes.
///
/// It is the prefix, then a suite, then a number, then a token: four parts, and the last two are
/// checked for their form. A name of fewer parts is one an earlier version of these suites made and
/// is not answered for here, and neither is one whose number or token is not what it should be. What
/// the number says is not asked: see [`remove_what_earlier_runs_left`].
fn is_one_of_ours(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(PREFIX) else {
        return false;
    };
    let mut parts = rest.rsplitn(3, '-');
    let (Some(token), Some(number), Some(suite)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    !suite.is_empty()
        && number.parse::<u32>().is_ok()
        && token.len() >= 16
        && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Takes the lock that the run of `directory` kept on its [`ALIVE`] file, and returns the open file
/// that now holds it, when the run has ended and nothing else holds the lock. Anything else, whether
/// the file is missing, cannot be opened, or is locked, or the lock cannot be asked about, returns
/// nothing, which leaves the directory where it is.
#[cfg(unix)]
fn take_the_lock_of_a_run_that_has_ended(directory: &Path) -> Option<std::fs::File> {
    let alive = std::fs::File::open(directory.join(ALIVE)).ok()?;
    alive.try_lock().ok().map(|()| alive)
}

/// Ends what runs a program from inside `directory`, and returns when none is left.
#[cfg(unix)]
pub fn end_what_runs_from(directory: &Path) {
    let _ = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "{END_WHAT_RUNS_FROM}\nend_what_runs_from \"${{1:?}}\""
        ))
        .arg("sh")
        .arg(directory)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// How long the workers of a host are given to end by themselves once its sessions are closed.
///
/// A worker ends as soon as its session's closure is done, which takes the closure's own grace and
/// drain and a margin for a busy machine, so a wait for it ends the moment the last one has. The
/// bound only says that a worker which is still there after it is not going to end.
#[cfg(unix)]
const WORKERS_END_WITHIN: Duration = Duration::from_secs(120);

/// A worker process of a host tree, as `ps` lists it.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worker {
    pub pid: i32,
    pub command: String,
}

/// A process as `ps` lists it: its number and the time it started, which together name one process
/// for as long as the system does not give the number to another one that starts in the same
/// second.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub pid: i32,
    pub started: String,
}

/// Reads the number and the start time from the front of a `ps` line, and returns them with the
/// rest of the line: `ps -o pid=,lstart=,...` gives the number, then the start as five words (the
/// weekday, the month, the day, the time and the year), then what was asked for after them.
#[cfg(unix)]
fn listed_front(line: &str) -> Option<(Listed, &str)> {
    let mut rest = line.trim_start();
    let (pid, after) = rest.split_once(char::is_whitespace)?;
    rest = after.trim_start();
    let mut started = Vec::new();
    for _ in 0..5 {
        let (word, after) = rest.split_once(char::is_whitespace)?;
        started.push(word);
        rest = after.trim_start();
    }
    Some((
        Listed {
            pid: pid.parse().ok()?,
            started: started.join(" "),
        },
        rest,
    ))
}

/// The processes `listing`, which is `ps axww -o pid=,lstart=,stat=,comm=`, shows running with a
/// program called `kr-worker`.
///
/// `comm` is the program alone, which is what tells it from its arguments: the path of the program
/// where the system gives one (macOS, with any spaces in it), and its name where it gives only that
/// (Linux). It is the rest of the line after the number, the start and the state, so nothing about
/// it is guessed from where an argument seems to begin. A process that has ended and has not been
/// waited for is listed, with a state that begins with `Z`, and is not a process that runs.
#[cfg(unix)]
pub fn worker_programs_in(listing: &str) -> Vec<Listed> {
    listing
        .lines()
        .filter_map(|line| {
            let (listed, rest) = listed_front(line)?;
            let (state, program) = rest.split_once(char::is_whitespace)?;
            let named = Path::new(program.trim())
                .file_name()
                .is_some_and(|name| name == "kr-worker");
            (named && !state.starts_with('Z')).then_some(listed)
        })
        .collect()
}

/// What the processes in `listing`, which is `ps -ww -o pid=,lstart=,args=`, were started with,
/// each with the number and the start time it was listed under.
#[cfg(unix)]
pub fn arguments_in(listing: &str) -> Vec<(Listed, String)> {
    listing
        .lines()
        .filter_map(|line| {
            let (listed, arguments) = listed_front(line)?;
            Some((listed, arguments.trim_end().to_owned()))
        })
        .collect()
}

/// Whether the arguments of a process, as `ps -o args=` lists them, name the host tree called
/// `host`: its runtime and state directories are inside it, and its name is a token of its own that
/// no other host has.
#[cfg(unix)]
pub fn names_host(arguments: &str, host: &str) -> bool {
    arguments.contains(&format!("/{host}/"))
}

/// The workers among `programs` whose arguments, in `arguments`, name the host tree called `host`.
///
/// What a process was started with is asked in a second listing, so a number that was a worker's
/// when the first was made and is another process's when the second is must not carry the worker's
/// program over to the other's arguments: a process is a worker only when the number and the start
/// time are the same in both.
#[cfg(unix)]
pub fn workers_among(
    programs: &[Listed],
    arguments: &[(Listed, String)],
    host: &str,
) -> Vec<Worker> {
    programs
        .iter()
        .filter_map(|program| {
            let (_, command) = arguments.iter().find(|(listed, _)| listed == program)?;
            names_host(command, host).then(|| Worker {
                pid: program.pid,
                command: command.clone(),
            })
        })
        .collect()
}

/// Runs `ps` with `arguments`, and says what it wrote.
///
/// `ps` ends with 0 when it listed a process, and with 1 when it kept none: no number it was asked
/// about has a process, or it failed, and its status does not say which. So only 0 is an answer,
/// and every listing here is made to list at least one process (`ax` lists `ps` itself, and a list
/// of numbers has this process's own among them), which makes any other status a failure to list,
/// returned with what `ps` said, so that a worker is never taken to be gone because `ps` did not
/// answer. The time is written by the C locale on both systems: macOS formats it in the caller's
/// own locale, which does not always give five words.
#[cfg(unix)]
fn ps(arguments: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("/bin/ps")
        .args(arguments)
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| format!("ps could not be run: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ps ended with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The workers of the host tree at `root` that are running now.
///
/// # Errors
///
/// Returns why the processes could not be listed.
#[cfg(unix)]
pub fn workers_of(root: &Path) -> Result<Vec<Worker>, String> {
    let host = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} does not end in a name", root.display()))?;
    let programs = worker_programs_in(&ps(&["axww", "-o", "pid=,lstart=,stat=,comm="])?);
    if programs.is_empty() {
        return Ok(Vec::new());
    }
    // This process's own number is in the list so that `ps` always has one to list: it ends with 1
    // when it has none, which a candidate that ended since the first listing would otherwise cause.
    let numbers = programs
        .iter()
        .map(|listed| listed.pid)
        .chain(std::iter::once(
            i32::try_from(std::process::id()).map_err(|error| error.to_string())?,
        ))
        .map(|pid| pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let arguments = arguments_in(&ps(&["-ww", "-o", "pid=,lstart=,args=", "-p", &numbers])?);
    Ok(workers_among(&programs, &arguments, host))
}

/// Waits until no worker of the host tree at `root` runs, and ends any that goes on running past
/// [`WORKERS_END_WITHIN`], so that none can outlive the test that started it.
///
/// A host closes the sessions it created, and each worker ends with its session. A worker that did
/// not, because a close was refused, a daemon had stopped, or a session was made that the test did
/// not record, is not a worker anything will close later: it is detached from the test and from its
/// daemon, and runs its shell until the machine restarts. A host asks this when it ends, with its
/// daemon no longer serving, so nothing starts one after the look.
///
/// # Errors
///
/// Returns the workers that were still running and are now ended by force, or why the processes
/// could not be listed. A worker is never left running without this saying so.
#[cfg(unix)]
pub fn leave_no_worker_of(root: &Path) -> Result<(), String> {
    leave_no_worker_of_within(root, WORKERS_END_WITHIN)
}

/// [`leave_no_worker_of`] with the time the workers are given to end by themselves stated.
///
/// # Errors
///
/// As [`leave_no_worker_of`].
#[cfg(unix)]
pub fn leave_no_worker_of_within(root: &Path, within: Duration) -> Result<(), String> {
    let deadline = std::time::Instant::now() + within;
    let mut left = workers_of(root)?;
    while !left.is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        left = workers_of(root)?;
    }
    if left.is_empty() {
        return Ok(());
    }
    for worker in &left {
        // The number comes from the two listings made just before the check that found it, with no
        // wait between them and the signal, and was kept only where its start time was the same in
        // both. That protects the pairing of the two listings, not the signal: a worker that ends
        // after the second listing and before the signal could have its number given to any
        // process, whatever its start time, and that process would be signalled. The system gives
        // numbers out in turn and does not promise against it, so the window is made as short as
        // two `ps` runs allow, and is not nothing.
        if let Some(pid) = rustix::process::Pid::from_raw(worker.pid) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
    Err(format!(
        "{} workers of {} were still running {within:?} after the sessions were closed, and were \
         ended by force: {}",
        left.len(),
        root.display(),
        left.iter()
            .map(|worker| format!("{} ({})", worker.pid, worker.command))
            .collect::<Vec<_>>()
            .join("; ")
    ))
}

/// The `kr` these tests launch.
pub fn kr() -> PathBuf {
    command_binaries().join(format!("kr{}", std::env::consts::EXE_SUFFIX))
}

/// The restoration guard this test's `kr` launches, which is beside it.
pub fn kr_attach_guard() -> PathBuf {
    command_binaries().join(format!("kr-attach-guard{}", std::env::consts::EXE_SUFFIX))
}

/// Asserts that a `kr doctor` report, read as JSON, names each managed integration a host can do
/// without as one it does not have configured, and that the check says so as a thing that does not
/// apply and not as a warning or a failure: a host is complete without them.
pub fn the_managed_integrations_are_named_as_ones_the_host_does_without(
    report: &serde_json::Value,
) {
    use kr_client::services::ManagedService;

    let check = report["doctor"]["checks"]
        .as_array()
        .and_then(|checks| {
            checks
                .iter()
                .find(|check| check["id"] == "managed-services")
        })
        .unwrap_or_else(|| panic!("kr doctor reports the managed services: {report}"));
    assert_eq!(check["status"], "not_applicable", "{check}");
    let detail = check["detail"]
        .as_str()
        .unwrap_or_else(|| panic!("the check says what it found: {check}"));
    for service in [
        ManagedService::AccountLogin,
        ManagedService::RelayLeases,
        ManagedService::SyncBackup,
        ManagedService::ManagedInference,
    ] {
        assert!(
            detail.contains(&format!("{}: not configured", service.as_str())),
            "{} is named as not configured: {check}",
            service.as_str()
        );
    }
}
