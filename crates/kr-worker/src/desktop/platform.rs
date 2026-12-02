//! Reading one login session, on each platform, and asking cheaply whether it is still there.
//!
//! Every platform names a graphical login differently, and macOS and Linux each have one process
//! that owns it. That process is the anchor of this module: it supplies the login-session
//! generation and it answers the question a desktop-bound session asks over and over. Windows has
//! none an account can read, and says so below.
//!
//! | Platform | The login session | Its owning process |
//! | --- | --- | --- |
//! | macOS | the Aqua security session behind the user's `gui` launchd domain | `loginwindow`, which the domain names as its creator |
//! | Linux | the login manager's session for this user's graphical login | the session's leader |
//! | Windows | the interactive logon session | none: Terminal Services' record of the session |
//!
//! Anchoring on a process buys two things. The generation is the kernel's own start value for that
//! process, so two logins that happen to share a session number are told apart wherever the
//! platform starts that process afresh for each login, which macOS and Linux both do. And the
//! recheck is one kernel query about a recorded identity —
//! [`kr_ipc::identity::process_state`] — rather than another conversation with the platform's
//! session facilities. That matters because a live session asks the question on every wake of its
//! supervision, and a reading that cost a subprocess each time would spend more of a processor on
//! watching nothing happen than the whole host is allowed while idle.
//!
//! Windows has no such process for an account to read. The logon process of a session belongs to
//! the system, and an account without administrative rights, or an administrator whose token is
//! not elevated, cannot open it to read its start time. The Windows reader asks Terminal Services
//! instead, which answers the account about its own sessions: the generation is the time the
//! session's user logged on, and a login is rechecked by asking again, no more often than the slower
//! cadence that a platform conversation gets.
//!
//! # Three answers, not two
//!
//! [`Reading`] separates *there is no graphical login* from *this host could not find out*. The
//! distinction decides whether a desktop-bound session closes: a platform that says the login
//! session has gone is a logout, and a platform that would not answer is an unknown, which leaves
//! the previous answer standing. A reading that cannot name the login-session generation is not a
//! desktop at all, because a platform session number without a generation cannot tell one login
//! from the next one to be given that number.

use kr_protocol::desktop::{
    DesktopAvailability, DesktopGenerationSource, DesktopSessionKind, DisplayServer,
};
use kr_protocol::identity::ProcessStartIdentity;

/// One login session, as the platform describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Login {
    /// Which platform facility named it.
    pub kind: DesktopSessionKind,
    /// The platform's own identifier for it.
    pub platform_session: Option<String>,
    /// The generation: the owning process's start value, or on Windows the session's logon time.
    pub generation: Option<u64>,
    /// What the generation was read from.
    pub generation_source: DesktopGenerationSource,
    /// The process that owns the login session, where the platform names one an account can read.
    /// Windows names none.
    pub anchor: Option<ProcessStartIdentity>,
    /// Whether the session has graphical access.
    pub graphic_access: bool,
    /// Whether it is a remote login.
    pub remote: bool,
    /// Whether it is usable right now.
    pub availability: DesktopAvailability,
    /// The display server it presents.
    pub display_server: DisplayServer,
    /// The desktop environment or compositor it runs, where the platform names one.
    pub compositor: Option<String>,
}

impl Login {
    /// Returns the login of a context bound to no login session.
    ///
    /// It is what a headless context takes and what a platform that named no graphical login
    /// leaves. Either way it records that no login session was taken, which is not the same as the
    /// platform having placed the context outside one.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            kind: DesktopSessionKind::None,
            platform_session: None,
            generation: None,
            generation_source: DesktopGenerationSource::Unavailable,
            anchor: None,
            graphic_access: false,
            remote: false,
            availability: DesktopAvailability::Unknown,
            display_server: DisplayServer::None,
            compositor: None,
        }
    }

    /// Returns whether this reading names a graphical login session completely.
    ///
    /// Completely is the operative word. A reading with an identifier and no generation names a
    /// number that the platform may hand out again, and a desktop identity built on it would say a
    /// session created in one login belongs to the next.
    #[must_use]
    pub fn is_desktop(&self) -> bool {
        self.kind != DesktopSessionKind::None
            && self.platform_session.is_some()
            && self.generation.is_some()
    }
}

/// What a platform said when it was asked about this user's graphical login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    /// It described one.
    Desktop(Login),
    /// It answered, and this user has no graphical login session.
    None,
    /// It did not answer, so neither conclusion is established.
    Unavailable,
}

impl Reading {
    /// Returns the login this reading describes, where it describes one.
    #[must_use]
    pub const fn login(&self) -> Option<&Login> {
        match self {
            Self::Desktop(login) => Some(login),
            Self::None | Self::Unavailable => None,
        }
    }

    /// Returns the login this reading describes, or the empty one.
    #[must_use]
    pub fn login_or_none(&self) -> Login {
        self.login().cloned().unwrap_or_else(Login::none)
    }
}

/// Whether a login session this host recorded is still the one that is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// It is still there.
    Present,
    /// It has ended. A desktop-bound session closes with `desktop_lost`.
    Ended,
    /// The platform did not answer. Neither conclusion is established.
    Unknown,
}

/// Asks whether a recorded login session's owning process is still running.
///
/// The recorded owning process is the question. A process identifier alone would be worthless —
/// the operating system reuses one within milliseconds — so the recorded start identity is
/// compared with it, which is what makes a new login's owning process a different answer rather
/// than the same one.
#[must_use]
pub fn presence(anchor: Option<&ProcessStartIdentity>) -> Presence {
    let Some(anchor) = anchor else {
        // Nothing was anchored, so nothing here can say. The caller asks the platform again
        // instead, on its own slower cadence.
        return Presence::Unknown;
    };
    match kr_ipc::identity::process_state(anchor) {
        kr_ipc::identity::ProcessState::Running => Presence::Present,
        // "Ended" from a comparison can mean two things: the process is gone or has been
        // replaced, or the platform described it with no start value at all, which is what a
        // reader that could not open the process returns. The second is not a death, so the
        // process is read again here and the whole identity compared.
        kr_ipc::identity::ProcessState::Ended => {
            let Ok(pid) = u32::try_from(anchor.pid.get()) else {
                return Presence::Ended;
            };
            match kr_ipc::identity::process_start_identity(pid) {
                // The same process after all: the first comparison was against a reading the
                // platform would not give.
                Ok(again) if &again == anchor => Presence::Present,
                // A reading with no start value is a process the platform would not describe.
                Ok(again) if again.start_value.get() == 0 => Presence::Unknown,
                Ok(_) => Presence::Ended,
                // The kernel answered once and not twice. Neither answer is established.
                Err(_) => Presence::Unknown,
            }
        }
        kr_ipc::identity::ProcessState::Unknown { .. } => Presence::Unknown,
    }
}

/// Reads the graphical login session this process's user currently has.
#[must_use]
pub fn read_login(uid: u32) -> Reading {
    implementation::read_login(uid)
}

/// Asks whether the login session a host recorded, named by the platform's own identifier, is
/// still there.
///
/// This is a different question from which login session the user has now, and it has to be.
/// Linux and Windows both let one user hold several login sessions at once, so a live desktop that
/// is not the recorded one says nothing about the recorded one: a session whose own login is still
/// running must never be recorded as having lost it, and a session whose login has ended must not
/// be excused because another login exists.
///
/// The recorded generation is compared where the platform gives one, which tells a reused session
/// number apart from the login that held it before, as far as that platform's generation allows.
#[must_use]
pub fn named_presence(session: &str, generation: Option<u64>, uid: u32) -> Presence {
    implementation::named_presence(session, generation, uid)
}

/// What running a platform command produced.
#[cfg(any(target_os = "macos", target_os = "linux"))]
enum Printed {
    /// It ran and succeeded.
    Output(String),
    /// It ran and reported a failure, with what it said about it.
    ///
    /// A failure is an answer only when the platform said which failure it was. A facility that
    /// could not reach its own service, or that refused for a reason of its own, has not
    /// established that a login session is gone, and treating it as though it had would close a
    /// live session.
    Failed(String),
    /// It could not be run at all, so the platform was never asked.
    NotRun,
}

/// Runs a platform command and says what came of it.
///
/// The difference between a command that failed and one that never ran is part of the distinction
/// [`Reading`] exists for; the other part is what a failure said. Nothing here interpolates text
/// into a command line: the argument vector is a vector.
///
/// The programs run here are the only ones an idle worker starts beside its root shell. The
/// idle-session case in `tests/host.rs` names them, so a program added here is added there.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run(program: &str, arguments: &[&str]) -> Printed {
    // The child writes to files of this reading's own rather than to pipes. A pipe has to be read
    // while the child runs, or the child blocks on a full one; reading it needs either a thread or
    // a non-blocking descriptor, and a descendant that inherited the pipe can hold that reader
    // open long after the child this host started has gone. A file has none of those properties:
    // nothing has to read it while the command runs, and a descendant still holding it open costs
    // this host nothing.
    // A reading that has run out of its time starts nothing more.
    if reading_is_over() {
        return Printed::NotRun;
    }
    let Some((out, err, directory)) = capture_files() else {
        return Printed::NotRun;
    };
    // `zip` takes both handles: where one file could not be made, the other is closed before the
    // directory goes, because a filesystem without POSIX deletion keeps a file something holds.
    let Some((to_out, to_err)) = new_file(&out).zip(new_file(&err)) else {
        let _ = std::fs::remove_dir_all(&directory);
        return Printed::NotRun;
    };
    let started = {
        #[cfg(feature = "testing")]
        let program = probe_program(program);
        // A build with the `manager-stand-in` feature starts a run's stand-in service manager in
        // the place of `launchctl` when the run names one, and then refuses a command of any
        // service-manager program in a run that names a stand-in or in a marked installation: a
        // substitution that did not happen reaches that second check with the real program, so
        // such a run never reads the account's own manager here. A refused reading is one that
        // was not run.
        #[cfg(feature = "manager-stand-in")]
        let program =
            match kr_ipc::testing::manager_stand_in::substituted(std::path::Path::new(&program)) {
                Ok(program) => program,
                Err(_) => {
                    let _ = std::fs::remove_dir_all(&directory);
                    return Printed::NotRun;
                }
            };
        #[cfg(feature = "manager-stand-in")]
        {
            if kr_ipc::testing::manager_stand_in::refusal_after(&program).is_some() {
                let _ = std::fs::remove_dir_all(&directory);
                return Printed::NotRun;
            }
        }
        let mut command = std::process::Command::new(program);
        command
            .args(arguments)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(to_out))
            .stderr(std::process::Stdio::from(to_err));
        // A group of its own, ended with the command: a descendant that outlived it would hold the
        // capture files and run on after the reading was made.
        super::children::in_a_group_of_its_own(&mut command);
        #[cfg(feature = "testing")]
        kr_ipc::testing::created::note_here("question", &command);
        // Started under the lock every start of this worker's takes, for the call that creates the
        // process and no longer. A reading that cannot take it by its own deadline is not run.
        let Ok(_inheriting) = crate::inheriting::inheriting_by(start_lock_by()) else {
            let _ = std::fs::remove_dir_all(&directory);
            return Printed::NotRun;
        };
        command.spawn()
    };
    let Ok(mut child) = started else {
        let _ = std::fs::remove_dir_all(&directory);
        return Printed::NotRun;
    };
    // The reading has a deadline. A session facility that has stopped answering must not hold this
    // probe open: what a command that did not finish in time establishes is nothing, which is what
    // `NotRun` means, and never that a desktop ended.
    let started = std::time::Instant::now();
    let mut ended = false;
    let status = loop {
        match super::children::poll(&mut child) {
            Ok(Some(status)) => {
                ended = true;
                break Some(status);
            }
            Ok(None) => {}
            // The wait itself failed, which says nothing about the child: it is ended and reaped
            // below rather than left behind.
            Err(_) => break None,
        }
        if started.elapsed() >= probe_deadline() || reading_is_over() {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if !ended {
        // Terminated and collected: a child left running would outlive every probe after it. The
        // group goes with it. A child that cannot be collected at once is waited for only within
        // what is left of the reading's time and then on a thread of its own, because a reading
        // that waited longer would answer late. This hand-off has no case of its own, by choice: a
        // child that the system can collect at once cannot tell it from a dropped child, and a
        // child that stays not collectable after SIGKILL cannot be made in a case.
        super::children::end_group(&child);
        let _ = child.kill();
        super::children::collect_by(child, collection_bound());
    }
    let Some(status) = status else {
        // Nothing is read from a command that did not finish. A descendant it left behind can
        // still be writing into these files, so what is in them now is half a reading, and half a
        // reading answers nothing this probe asked.
        let _ = std::fs::remove_dir_all(&directory);
        return Printed::NotRun;
    };
    // The capture is read within the same bound: time that has run out leaves nothing to read it
    // with, which is a reading that did not finish.
    let over = || reading_is_over() || started.elapsed() >= probe_deadline();
    let captured = read_capture(&out, over).zip(read_capture(&err, over));
    // The directory goes whether or not it could be read. A descendant that still holds one of
    // the files keeps it on a filesystem that has no POSIX deletion; that is a file in the
    // platform's temporary directory, which the platform clears, and not a reading this host owes
    // anybody.
    let _ = std::fs::remove_dir_all(&directory);
    let Some((printed, failed)) = captured else {
        // A capture this host could not read is not empty output. Empty output is an answer here:
        // Linux reads it as no graphical session. This probe has no answer, which is what
        // `NotRun` says.
        return Printed::NotRun;
    };
    if status.success() {
        Printed::Output(String::from_utf8_lossy(&printed).into_owned())
    } else {
        let mut said = String::from_utf8_lossy(&failed).into_owned();
        said.push_str(&String::from_utf8_lossy(&printed));
        Printed::Failed(said.to_ascii_lowercase())
    }
}

std::thread_local! {
    /// The instant by which every platform command this thread starts must be over, where the
    /// reading it is part of has a deadline of its own.
    static READING_ENDS: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `reading` with every platform command in it held to what is left of `limit` as well as to
/// its own bound.
///
/// A reading is several commands one after another, each with a bound of its own, so a deadline
/// that the reading has to meet cannot be given to each command separately: the commands share the
/// one instant at which it ends, and a command that would start after it starts nothing. What a
/// reading that ran out of time says is what a command that did not finish says: nothing.
pub fn within<T>(limit: std::time::Duration, reading: impl FnOnce() -> T) -> T {
    let ends = std::time::Instant::now() + limit;
    let _restore = RestoreReadingEnds(READING_ENDS.with(|cell| cell.replace(Some(ends))));
    reading()
}

/// Puts back the instant a reading found when it started, however the reading ends.
///
/// A reading that panics unwinds through here, and an instant left behind on a thread that a pool
/// reuses would make every later reading on it start nothing.
struct RestoreReadingEnds(Option<std::time::Instant>);

impl Drop for RestoreReadingEnds {
    fn drop(&mut self) {
        READING_ENDS.with(|cell| cell.set(self.0));
    }
}

/// Whether the deadline of the reading this thread is making has passed.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn reading_is_over() -> bool {
    READING_ENDS
        .with(std::cell::Cell::get)
        .is_some_and(|ends| std::time::Instant::now() >= ends)
}

/// The latest a start of this reading waits for the start lock: the reading's own deadline, or the
/// lock's own wait when that is sooner or the reading has no deadline.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn start_lock_by() -> std::time::Instant {
    let own = std::time::Instant::now() + crate::inheriting::START_LOCK_WAIT;
    READING_ENDS
        .with(std::cell::Cell::get)
        .map_or(own, |ends| ends.min(own))
}

/// How long a command that was ended is waited for before it is collected on a thread of its own:
/// what is left of the reading's time, and never more than [`super::children::COLLECT`].
///
/// A reading that has no deadline of its own is held to the second bound alone.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn collection_bound() -> std::time::Duration {
    READING_ENDS
        .with(std::cell::Cell::get)
        .map_or(super::children::COLLECT, |ends| {
            ends.saturating_duration_since(std::time::Instant::now())
                .min(super::children::COLLECT)
        })
}

/// Returns the two files one reading captures into, in a directory of its own.
///
/// A directory of its own so the two names cannot collide with another reading's, and so removing
/// it takes both files with it however the reading ended.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn capture_files() -> Option<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)> {
    let directory = std::env::temp_dir().join(format!("kr-desktop-{}", kr_ipc::new_uuid()));
    // `create_dir` and not `create_dir_all`: a directory that is already there is one this host
    // did not make, and on a shared temporary directory that is somebody else's to write in.
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt as _;

        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    builder.create(&directory).ok()?;
    Some((directory.join("out"), directory.join("err"), directory))
}

/// Creates one capture file, which must be this reading's own.
///
/// `create_new` and not `create`: a file already at that name is one this host did not make, and a
/// name that resolves through somebody else's symbolic link is somebody else's file to truncate.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn new_file(path: &std::path::Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        options.mode(0o600);
    }
    options.open(path).ok()
}

/// The most one capture this host reads from a platform command it ran.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const CAPTURE_LIMIT: u64 = 1024 * 1024;

/// Reads one capture, up to [`CAPTURE_LIMIT`], in blocks, or nothing where it could not be read or
/// where `over` says the time for it has run out, before a block is read.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_capture(path: &std::path::Path, over: impl Fn() -> bool) -> Option<Vec<u8>> {
    use std::io::Read as _;

    let mut file = std::fs::File::open(path).ok()?.take(CAPTURE_LIMIT);
    let mut said = Vec::new();
    let mut block = [0_u8; 64 * 1024];
    loop {
        if over() {
            return None;
        }
        match file.read(&mut block) {
            Ok(0) => return Some(said),
            Ok(count) => said.extend_from_slice(&block[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// How long a platform command is given before the reading is abandoned.
///
/// Generous for a question that normally answers in milliseconds, and short enough that a facility
/// which has stopped answering is noticed within one watch cadence.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const PROBE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// What this host's own tests asked the deadline to be, in milliseconds, or [`u64::MAX`] when none
/// did.
#[cfg(all(feature = "testing", any(target_os = "macos", target_os = "linux")))]
static PROBE_DEADLINE_ASKED_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

/// Holds every platform command to `deadline` from here on, one that is already running included,
/// for this host's own tests; `None` gives them the deadline they are shipped with again.
///
/// A test that needs a reading to stay outstanding while it works, and to end when it says so,
/// cannot do that with a deadline the clock runs out. The value is the process's, so such a test
/// runs in a process of its own.
#[cfg(all(feature = "testing", any(target_os = "macos", target_os = "linux")))]
pub fn set_probe_deadline(deadline: Option<std::time::Duration>) {
    let millis = deadline.map_or(u64::MAX, |deadline| {
        u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX - 1)
    });
    PROBE_DEADLINE_ASKED_MS.store(millis, std::sync::atomic::Ordering::Release);
}

/// The program this host's own tests asked every platform command to run in place of the one it is
/// given, or nothing when none did.
#[cfg(all(feature = "testing", any(target_os = "macos", target_os = "linux")))]
static PROBE_PROGRAM: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Runs `program` in place of the program every platform command is given, with the arguments it
/// was given, for this host's own tests; `None` gives them back the programs they are shipped
/// with.
///
/// A platform command is named by its absolute path on some platforms (macOS reads its graphical
/// login through `/bin/launchctl`), so a test cannot put its own on the search path as it can for
/// the others. The value is the process's, so a test that sets it runs in a process of its own.
#[cfg(all(feature = "testing", any(target_os = "macos", target_os = "linux")))]
pub fn set_probe_program(program: Option<&std::path::Path>) {
    *PROBE_PROGRAM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        program.map(|program| program.display().to_string());
}

/// The program a platform command runs: the one it is given, unless a test named another.
#[cfg(all(feature = "testing", any(target_os = "macos", target_os = "linux")))]
fn probe_program(asked: &str) -> String {
    PROBE_PROGRAM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| asked.to_owned())
}

/// The deadline a platform command is held to now: [`PROBE_DEADLINE`], unless a test moved it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn probe_deadline() -> std::time::Duration {
    #[cfg(feature = "testing")]
    {
        let asked = PROBE_DEADLINE_ASKED_MS.load(std::sync::atomic::Ordering::Acquire);
        if asked != u64::MAX {
            return std::time::Duration::from_millis(asked);
        }
    }
    PROBE_DEADLINE
}

/// Returns whether a platform's own words say the thing asked about is not there.
///
/// Only these answers are absence. Everything else a facility can fail with — a service it could
/// not reach, a permission it did not have, a version that does not know the question — leaves the
/// question open. Only the two platforms whose session facilities name what is missing use this.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn says_absent(said: &str, absent: &[&str]) -> bool {
    absent.iter().any(|phrase| said.contains(phrase))
}

/// Reads the start identity of a login session's owning process.
///
/// A start value of zero is not a start value: it is what a platform reader returns when it could
/// not open the process. Treating it as a generation would give every unreadable process the same
/// one.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn anchor(pid: u32) -> Option<ProcessStartIdentity> {
    kr_ipc::identity::process_start_identity(pid)
        .ok()
        .filter(|identity| identity.start_value.get() > 0)
}

/// How many lines of a domain description are read before the header is taken to have ended.
///
/// The description continues with every service in the domain, which is hundreds of lines and
/// nothing this module wants. The fields it does want are at the top.
#[cfg(target_os = "macos")]
const HEADER_LINES: usize = 64;

#[cfg(target_os = "macos")]
mod implementation {
    use super::{Login, Presence, Printed, Reading, anchor, run};
    use kr_protocol::desktop::{
        DesktopAvailability, DesktopGenerationSource, DesktopSessionKind, DisplayServer,
    };

    /// Reads the user's Aqua login session through their graphical launchd domain.
    ///
    /// The domain is the login session: it exists while the user is logged in graphically, it
    /// carries the security session identifier as its handle, and it names the process that
    /// created it. A user with no graphical login has no such domain, and the command says so by
    /// failing.
    pub(super) fn read_login(uid: u32) -> Reading {
        let printed = match run("/bin/launchctl", &["print", &format!("gui/{uid}")]) {
            Printed::Output(printed) => printed,
            // The domain is not there, which is what a graphical logout leaves behind. Any other
            // failure is this host not finding out.
            Printed::Failed(said) => {
                return if super::says_absent(&said, DOMAIN_ABSENT) {
                    Reading::None
                } else {
                    Reading::Unavailable
                };
            }
            Printed::NotRun => return Reading::Unavailable,
        };
        let fields = super::domain_header(&printed);
        let Some(handle) = fields
            .iter()
            .find(|(key, _)| *key == "handle")
            .map(|(_, value)| (*value).to_owned())
        else {
            return Reading::Unavailable;
        };
        // `session = Aqua` is the domain saying it is the graphical one. A background domain
        // carries no desktop, and a session whose name this host does not recognise is not
        // presented as one.
        if !fields
            .iter()
            .any(|(key, value)| *key == "session" && *value == "Aqua")
        {
            return Reading::None;
        }
        let creator = fields
            .iter()
            .find(|(key, _)| *key == "creator")
            .and_then(|(_, value)| super::creator_pid(value));
        let anchored = creator.and_then(anchor);
        if anchored.is_none() {
            // The domain is there and the process that owns it is not readable, so this host
            // cannot name the generation. Half an identity is not one.
            return Reading::Unavailable;
        }
        Reading::Desktop(Login {
            kind: DesktopSessionKind::MacosSecuritySession,
            platform_session: Some(handle),
            generation: anchored.as_ref().map(|identity| identity.start_value.get()),
            generation_source: DesktopGenerationSource::MacosSessionCreator,
            anchor: anchored,
            graphic_access: true,
            // A macOS screen-sharing client joins the console user's own session rather than
            // creating a second one, so this host does not present an Aqua session as remote.
            remote: false,
            availability: availability(),
            display_server: DisplayServer::Quartz,
            compositor: Some("Aqua".to_owned()),
        })
    }

    /// Asks whether a recorded Aqua login session is still there.
    ///
    /// One user has at most one Aqua session at a time: the graphical domain is the user's own,
    /// and switching users gives the other account its own domain rather than this one a second
    /// session. So reading the domain for this user is a question about the recorded session, and
    /// a domain that carries another security session or another creator is that session gone.
    pub(super) fn named_presence(session: &str, generation: Option<u64>, uid: u32) -> Presence {
        match read_login(uid) {
            Reading::Desktop(live) => {
                let same_session = live.platform_session.as_deref() == Some(session);
                let same_generation = match (live.generation, generation) {
                    (Some(live), Some(recorded)) => live == recorded,
                    // Nothing recorded a generation to compare, so the session identifier is all
                    // there is to go on.
                    _ => true,
                };
                if same_session && same_generation {
                    Presence::Present
                } else {
                    Presence::Ended
                }
            }
            // The user has no graphical login at all, so the recorded one is not there either.
            Reading::None => Presence::Ended,
            Reading::Unavailable => Presence::Unknown,
        }
    }

    /// Reads whether the session's screen is locked.
    ///
    /// The window server publishes the lock state in the device registry while the screen is
    /// locked and publishes nothing while it is not, so an absent key is an answer rather than a
    /// failure. What it publishes is about the console session, so it is an answer about this
    /// session only while this session is the one at the console: with another user switched in,
    /// the reading describes their screen and this host says it does not know.
    fn availability() -> DesktopAvailability {
        if !at_the_console() {
            return DesktopAvailability::Unknown;
        }
        match run("/usr/sbin/ioreg", &["-n", "Root", "-d1", "-k", LOCK_KEY]) {
            Printed::Output(printed) => {
                if printed
                    .lines()
                    .any(|line| line.contains(LOCK_KEY) && line.contains("Yes"))
                {
                    DesktopAvailability::Locked
                } else {
                    DesktopAvailability::Available
                }
            }
            Printed::Failed(_) | Printed::NotRun => DesktopAvailability::Unknown,
        }
    }

    /// Returns whether this user is the one at the console.
    ///
    /// The console device belongs to the user whose session is at the machine's own screen, which
    /// is the session the registry's lock state is about.
    fn at_the_console() -> bool {
        let Ok(metadata) = std::fs::metadata("/dev/console") else {
            return false;
        };
        use std::os::unix::fs::MetadataExt as _;
        metadata.uid() == kr_ipc::paths::current_uid()
    }

    /// The device-registry key the window server publishes while the screen is locked.
    const LOCK_KEY: &str = "CGSSessionScreenIsLocked";

    /// What the service manager says when a graphical domain is not there.
    const DOMAIN_ABSENT: &[&str] = &[
        "could not find domain",
        "no such process",
        "domain does not",
    ];
}

#[cfg(target_os = "linux")]
mod implementation {
    use super::{Login, Presence, Printed, Reading, anchor, run};
    use kr_protocol::desktop::{DesktopGenerationSource, DesktopSessionKind, DisplayServer};

    /// Reads the user's graphical login session through the login manager.
    ///
    /// The login manager is asked rather than its private state files read: the files carry a
    /// notice not to parse them, and `loginctl` is the documented way to the same facts. The
    /// user's display session is the graphical one; this process's own session is used when the
    /// login manager names it, because a worker started inside a session belongs to that one.
    pub(super) fn read_login(uid: u32) -> Reading {
        let id = match session_id(uid) {
            Ok(Some(id)) => id,
            Ok(None) => return Reading::None,
            Err(()) => return Reading::Unavailable,
        };
        let printed = match run(
            "loginctl",
            &[
                "show-session",
                &id,
                "--property=Type",
                "--property=Class",
                "--property=State",
                "--property=Remote",
                "--property=LockedHint",
                "--property=Active",
                "--property=Leader",
                "--property=Desktop",
                "--property=Name",
            ],
        ) {
            Printed::Output(printed) => printed,
            // The manager answered that it has no such session, which is what a logout leaves.
            // A manager that could not answer at all has established nothing.
            Printed::Failed(said) => {
                return if super::says_absent(&said, SESSION_ABSENT) {
                    Reading::None
                } else {
                    Reading::Unavailable
                };
            }
            Printed::NotRun => return Reading::Unavailable,
        };
        let fields = super::key_values(&printed);
        let field = |name: &str| {
            fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        let display_server = match field("Type").unwrap_or_default().as_str() {
            "x11" => DisplayServer::X11,
            "wayland" => DisplayServer::Wayland,
            // A text login is not a desktop. Reporting it as one would offer a display that is
            // not there.
            "tty" | "" => return Reading::None,
            _ => DisplayServer::Unknown,
        };
        let anchored = field("Leader")
            .and_then(|value| value.parse::<u32>().ok())
            .and_then(anchor);
        if anchored.is_none() {
            // The session is there and its leader is not readable, so the generation cannot be
            // named and this reading is not an identity.
            return Reading::Unavailable;
        }
        let state = field("State").unwrap_or_default();
        let locked = field("LockedHint").is_some_and(|value| value == "yes");
        let active = field("Active").is_some_and(|value| value == "yes");
        Reading::Desktop(Login {
            kind: DesktopSessionKind::LinuxLogind,
            platform_session: Some(id),
            generation: anchored.as_ref().map(|identity| identity.start_value.get()),
            generation_source: DesktopGenerationSource::LinuxSessionLeader,
            anchor: anchored,
            graphic_access: true,
            remote: field("Remote").is_some_and(|value| value == "yes"),
            availability: super::availability(&state, locked, active),
            display_server,
            compositor: field("Desktop").filter(|value| !value.is_empty()),
        })
    }

    /// Asks whether a recorded login session is still there.
    ///
    /// The session is asked about by its own identifier, because this user can be logged in to
    /// several sessions at once and the one this host reads first is not necessarily the one being
    /// asked about. The manager saying it has no such session is a logout; a manager that could
    /// not answer establishes nothing.
    pub(super) fn named_presence(session: &str, generation: Option<u64>, _uid: u32) -> Presence {
        let printed = match run("loginctl", &["show-session", session, "--property=Leader"]) {
            Printed::Output(printed) => printed,
            Printed::Failed(said) => {
                return if super::says_absent(&said, SESSION_ABSENT) {
                    Presence::Ended
                } else {
                    Presence::Unknown
                };
            }
            Printed::NotRun => return Presence::Unknown,
        };
        let leader = super::key_values(&printed)
            .into_iter()
            .find(|(key, _)| key == "Leader")
            .and_then(|(_, value)| value.parse::<u32>().ok())
            .and_then(anchor);
        match (leader, generation) {
            // The session number came round again for another login: the session the manager
            // describes is led by a different process from the recorded one.
            (Some(live), Some(recorded)) if live.start_value.get() != recorded => Presence::Ended,
            (Some(_), _) => Presence::Present,
            // The session is described and its leader is not readable, so nothing is established.
            (None, _) => Presence::Unknown,
        }
    }

    /// Returns the graphical session identifier to read, or nothing when there is none.
    ///
    /// The error is the login manager not answering, which is a different thing from the user not
    /// having a graphical session.
    fn session_id(uid: u32) -> Result<Option<String>, ()> {
        if let Ok(own) = std::env::var("XDG_SESSION_ID")
            && !own.trim().is_empty()
        {
            return Ok(Some(own.trim().to_owned()));
        }
        match run(
            "loginctl",
            &["show-user", &uid.to_string(), "--property=Display"],
        ) {
            Printed::Output(printed) => Ok(super::key_values(&printed)
                .into_iter()
                .find(|(key, _)| key == "Display")
                .map(|(_, value)| value)
                .filter(|value| !value.is_empty())),
            // The manager has no record of this user, so the user has no session. Anything else
            // it failed with leaves the question open.
            Printed::Failed(said) => {
                if super::says_absent(&said, SESSION_ABSENT) {
                    Ok(None)
                } else {
                    Err(())
                }
            }
            Printed::NotRun => Err(()),
        }
    }

    /// What the login manager says when a user or a session is not there.
    const SESSION_ABSENT: &[&str] = &[
        "no such session",
        "no session",
        "no such user",
        "no such device or address",
        "not been found",
    ];
}

#[cfg(windows)]
mod implementation {
    use super::{Presence, Reading, logon, presence_of, reading_of};

    /// Reads the interactive logon session this process runs in.
    ///
    /// The session number is what matters and the account name is not enough: the same account
    /// signs in to different sessions over a remote desktop connection and through user
    /// switching, and a worker belongs to exactly one of them. Terminal Services' record of the
    /// session supplies the generation, which is the time its user logged on: a session number
    /// that a later sign-in reuses has a later logon time. The record keeps the time of the most
    /// recent connection apart, so a reconnect is not meant to move it; no run of this host has
    /// reconnected a session to show that. The record is the account's to read for its own
    /// sessions, whatever the account's rights.
    pub(super) fn read_login(_uid: u32) -> Reading {
        let Ok(session) = kr_ipc::starter::current_session() else {
            return Reading::Unavailable;
        };
        // Session 0 is the service session. It has no desktop, and a worker started there is not
        // a desktop execution host whatever else is true of it.
        if session == 0 {
            return Reading::None;
        }
        reading_of(session, logon::record(session))
    }

    /// Asks whether a recorded interactive logon session is still there.
    ///
    /// The same account signs in to several sessions at once over a remote desktop connection and
    /// through user switching, so the session number is asked about directly rather than through
    /// the session this process happens to be in. A session number nobody is logged on in is a
    /// sign-out.
    pub(super) fn named_presence(session: &str, generation: Option<u64>, _uid: u32) -> Presence {
        let Ok(number) = session.parse::<u32>() else {
            return Presence::Unknown;
        };
        presence_of(generation, logon::record(number))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod implementation {
    use super::{Presence, Reading};

    /// A platform this host has no desktop reading for has no desktop.
    pub(super) const fn read_login(_uid: u32) -> Reading {
        Reading::None
    }

    /// A platform this host has no desktop reading for has nothing to ask about a session.
    pub(super) const fn named_presence(
        _session: &str,
        _generation: Option<u64>,
        _uid: u32,
    ) -> Presence {
        Presence::Unknown
    }
}

/// What Terminal Services said about one session.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    /// It described the session.
    Record(SessionRecord),
    /// It has no such session.
    NoSuchSession,
    /// It did not answer, or answered in a way this host cannot read.
    Unanswered,
}

/// The parts of Terminal Services' record of a session that name a login.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionRecord {
    /// When the session's user logged on, in the system's 100 ns ticks since 1601, or zero when
    /// nobody is logged on in the session.
    logon_time: u64,
    /// Whether the session is a remote desktop one.
    remote: bool,
}

/// Describes the login of the session a process runs in, from what Terminal Services said about it.
///
/// A session nobody is logged on in has no graphical login. A record that could not be had says
/// nothing either way.
#[cfg(any(windows, test))]
fn reading_of(session: u32, asked: Asked) -> Reading {
    match asked {
        // The process runs in this session, so a service that does not know it is a service that
        // cannot answer, not a session that is not there.
        Asked::Unanswered | Asked::NoSuchSession => Reading::Unavailable,
        Asked::Record(record) if record.logon_time == 0 => Reading::None,
        Asked::Record(record) => Reading::Desktop(Login {
            kind: DesktopSessionKind::WindowsInteractive,
            platform_session: Some(session.to_string()),
            generation: Some(record.logon_time),
            generation_source: DesktopGenerationSource::WindowsSessionLogon,
            anchor: None,
            graphic_access: true,
            remote: record.remote,
            // Whether the session is attended, locked or disconnected is not something this host
            // reads, and an unlocked desktop is not something it may assume.
            availability: DesktopAvailability::Unknown,
            display_server: DisplayServer::WindowsDesktop,
            compositor: None,
        }),
    }
}

/// Says whether the login a record names is still the one in its session number.
#[cfg(any(windows, test))]
fn presence_of(generation: Option<u64>, asked: Asked) -> Presence {
    match asked {
        Asked::Unanswered => Presence::Unknown,
        // Nobody is logged on in that session number now, so that login has ended.
        Asked::NoSuchSession => Presence::Ended,
        Asked::Record(record) if record.logon_time == 0 => Presence::Ended,
        // A later sign-in to the same session number logged on later.
        Asked::Record(record) => match generation {
            Some(recorded) if recorded != record.logon_time => Presence::Ended,
            _ => Presence::Present,
        },
    }
}

/// The error Terminal Services fails a query for one session with when it has no such session.
#[cfg(any(windows, test))]
const NO_SUCH_SESSION_ERROR: u32 = 7022;

/// What Terminal Services' query about one session returned, before anything is made of it.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum Query {
    /// A record that was read.
    Record(SessionRecord),
    /// The query failed, with this error when the system gave one.
    Failed(Option<u32>),
    /// The query succeeded and returned nothing this host can read: no buffer, a short one, or a
    /// logon time before the epoch.
    Unreadable,
}

/// What Terminal Services' list of sessions makes of a session number.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Listing {
    /// The list holds the number.
    Holds,
    /// The list was had and lacks the number.
    Lacks,
    /// The list could not be had, or came back with no session in it.
    Unread,
}

/// Says what the system's list of sessions makes of `session`, given the numbers it holds.
///
/// A host always has the services session, so a list with nothing in it is not an answer.
#[cfg(any(windows, test))]
fn listing_of(held: &[u32], session: u32) -> Listing {
    if held.is_empty() {
        Listing::Unread
    } else if held.contains(&session) {
        Listing::Holds
    } else {
        Listing::Lacks
    }
}

/// Says what Terminal Services answered about a session from what its query returned.
///
/// A record is the answer, and so is the error that says there is no such session. Any other
/// failure, and a success with nothing readable, say nothing about whether the session exists
/// (the system fails a query for a number it does not have in more than one way), so the list of
/// sessions is asked, and only when the query leaves the question open. A number the list lacks is
/// a session that is not there. A number it holds, and a list that cannot be had, leave the
/// question open.
#[cfg(any(windows, test))]
fn asked_of(query: Query, listing: impl FnOnce() -> Listing) -> Asked {
    match query {
        Query::Record(record) => Asked::Record(record),
        Query::Failed(Some(NO_SUCH_SESSION_ERROR)) => Asked::NoSuchSession,
        Query::Failed(_) | Query::Unreadable => match listing() {
            Listing::Lacks => Asked::NoSuchSession,
            Listing::Holds | Listing::Unread => Asked::Unanswered,
        },
    }
}

#[cfg(windows)]
mod logon;

/// Returns the single-depth fields of a printed domain description.
///
/// Only the header is read, and only its own fields: a nested block's contents are indented
/// further and a field whose value opens a block carries nothing this module wants.
#[cfg(target_os = "macos")]
fn domain_header(printed: &str) -> Vec<(&str, &str)> {
    printed
        .lines()
        .take(HEADER_LINES)
        .filter_map(|line| {
            let field = line.strip_prefix('\t')?;
            if field.starts_with('\t') {
                return None;
            }
            let (key, value) = field.split_once(" = ")?;
            (value != "{").then_some((key.trim(), value.trim()))
        })
        .collect()
}

/// Returns the process identifier a domain's creator field names.
///
/// The field reads `loginwindow[606]`: a program and the process it ran as.
#[cfg(target_os = "macos")]
fn creator_pid(creator: &str) -> Option<u32> {
    let (_, rest) = creator.rsplit_once('[')?;
    rest.trim_end_matches(']').parse().ok()
}

/// Returns the `Key=Value` pairs of a printed property listing.
#[cfg(target_os = "linux")]
fn key_values(printed: &str) -> Vec<(String, String)> {
    printed
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// Returns what a login manager's state means for a desktop's availability.
///
/// The three answers are different facts. A session that is closing is going away, and a
/// desktop-bound worker in it is about to lose its desktop. A session that is locked, or that a
/// user switch has moved out of the foreground, is still there: nothing about its processes
/// changes, which is why availability is reported separately from process life.
#[cfg(target_os = "linux")]
fn availability(state: &str, locked: bool, active: bool) -> DesktopAvailability {
    match state {
        "closing" => DesktopAvailability::Ended,
        "active" | "online" | "opening" => {
            if locked {
                DesktopAvailability::Locked
            } else if active {
                DesktopAvailability::Available
            } else {
                DesktopAvailability::Background
            }
        }
        _ => DesktopAvailability::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Asked, Listing, Login, Presence, Query, Reading, SessionRecord, asked_of, listing_of,
        presence, presence_of, reading_of,
    };
    #[cfg(target_os = "macos")]
    use super::{creator_pid, domain_header};

    #[cfg(target_os = "macos")]
    const PRINTED_DOMAIN: &str = "gui/501 = {\n\
         \ttype = login\n\
         \thandle = 100019\n\
         \tactive count = 450\n\
         \tcreator = loginwindow[606]\n\
         \tcreator euid = 0\n\
         \tsession = Aqua\n\
         \tsecurity context = {\n\
         \t\tuid = 501\n\
         \t\tasid = 100019\n\
         \t}\n\
         \tservices = {\n\
         \t\t0\tcom.apple.example\n\
         \t}\n\
         }\n";

    #[cfg(target_os = "macos")]
    #[test]
    fn the_domain_header_yields_the_session_and_its_creator() {
        let fields = domain_header(PRINTED_DOMAIN);
        assert_eq!(
            fields
                .iter()
                .find(|(key, _)| *key == "handle")
                .map(|(_, value)| *value),
            Some("100019")
        );
        assert_eq!(
            fields
                .iter()
                .find(|(key, _)| *key == "session")
                .map(|(_, value)| *value),
            Some("Aqua")
        );
        assert!(
            !fields.iter().any(|(key, _)| *key == "uid"),
            "a nested block's fields are not the domain's own"
        );
        assert!(
            !fields.iter().any(|(_, value)| *value == "{"),
            "a field that opens a block carries no value"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_creator_field_names_the_process_that_owns_the_login() {
        assert_eq!(creator_pid("loginwindow[606]"), Some(606));
        assert_eq!(creator_pid("launchd[1]"), Some(1));
        assert_eq!(creator_pid("loginwindow"), None);
    }

    #[test]
    fn a_reading_with_no_generation_is_not_a_desktop() {
        let mut login = Login::none();
        login.kind = kr_protocol::desktop::DesktopSessionKind::LinuxLogind;
        login.platform_session = Some("2".to_owned());
        assert!(
            !login.is_desktop(),
            "a session number the platform may hand out again is not an identity"
        );
        login.generation = Some(7);
        assert!(login.is_desktop());
    }

    #[test]
    fn nothing_anchored_is_unknown_rather_than_ended() {
        assert_eq!(presence(None), Presence::Unknown);
    }

    #[test]
    fn a_process_that_is_gone_is_ended_and_this_one_is_present() {
        let own = kr_ipc::identity::current_process_start_identity().expect("this process");
        assert_eq!(presence(Some(&own)), Presence::Present);
        // The same identifier with a start value no process of this identifier has. The kernel
        // describes the process and the start value disagrees, which is the reuse case.
        let mut reused = own.clone();
        reused.start_value = kr_protocol::scalars::U64::new(own.start_value.get() + 1);
        assert_eq!(presence(Some(&reused)), Presence::Ended);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_locked_or_switched_away_session_is_still_there_and_a_closing_one_is_not() {
        use super::availability;
        use kr_protocol::desktop::DesktopAvailability;

        assert_eq!(
            availability("active", false, true),
            DesktopAvailability::Available
        );
        assert_eq!(
            availability("active", true, true),
            DesktopAvailability::Locked
        );
        assert_eq!(
            availability("online", false, false),
            DesktopAvailability::Background
        );
        assert_eq!(
            availability("closing", false, false),
            DesktopAvailability::Ended
        );
        assert!(availability("active", true, true).is_present());
        assert!(!availability("closing", false, false).is_present());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_property_listing_yields_its_pairs() {
        let fields = super::key_values("Type=wayland\nLeader=1234\nDesktop=GNOME\n");
        assert_eq!(fields.len(), 3);
        assert!(fields.contains(&("Type".to_owned(), "wayland".to_owned())));
        assert!(fields.contains(&("Leader".to_owned(), "1234".to_owned())));
    }

    /// KR-REQ-03.18: a Windows session is a login when Terminal Services records a user logged on
    /// in it, whatever rights the asking account has, and the logon time is its generation.
    #[test]
    fn a_session_with_a_user_logged_on_is_a_login_generated_by_the_logon_time() {
        let asked = Asked::Record(SessionRecord {
            logon_time: 133_900_000_000_000_000,
            remote: false,
        });
        let Reading::Desktop(login) = reading_of(2, asked.clone()) else {
            panic!("a session with a user logged on is a login");
        };
        assert!(login.is_desktop(), "{login:?}");
        assert_eq!(login.platform_session.as_deref(), Some("2"));
        assert_eq!(login.generation, Some(133_900_000_000_000_000));
        assert!(
            login.anchor.is_none(),
            "no process an account can open owns a session"
        );

        // A later sign-in to the same session number is another login.
        let Reading::Desktop(later) = reading_of(
            2,
            Asked::Record(SessionRecord {
                logon_time: 133_900_000_000_000_001,
                remote: false,
            }),
        ) else {
            panic!("a later sign-in is a login");
        };
        assert_ne!(login.generation, later.generation);

        assert_eq!(
            presence_of(login.generation, asked.clone()),
            Presence::Present
        );
        assert_eq!(presence_of(Some(1), asked), Presence::Ended);
    }

    /// KR-REQ-03.18: a session nobody is logged on in, or one that is not there, is not a login,
    /// and a service that does not answer establishes neither.
    #[test]
    fn a_session_without_a_user_or_without_an_answer_is_not_taken_for_a_login() {
        let nobody = Asked::Record(SessionRecord {
            logon_time: 0,
            remote: false,
        });
        assert_eq!(reading_of(1, nobody.clone()), Reading::None);
        assert_eq!(presence_of(Some(5), nobody), Presence::Ended);

        assert_eq!(reading_of(1, Asked::NoSuchSession), Reading::Unavailable);
        assert_eq!(presence_of(Some(5), Asked::NoSuchSession), Presence::Ended);

        assert_eq!(reading_of(1, Asked::Unanswered), Reading::Unavailable);
        assert_eq!(presence_of(Some(5), Asked::Unanswered), Presence::Unknown);
    }

    /// KR-REQ-03.18: the system's list of sessions says a number is there, is not there, or says
    /// nothing, and a list with no session in it says nothing, because every host has the services
    /// session.
    #[test]
    fn the_list_of_sessions_settles_a_number_only_when_it_holds_sessions() {
        assert_eq!(listing_of(&[0, 2, 5], 5), Listing::Holds);
        assert_eq!(listing_of(&[0, 2, 5], 0), Listing::Holds);
        assert_eq!(listing_of(&[0, 2, 5], 4), Listing::Lacks);
        assert_eq!(listing_of(&[0, 2, 5], u32::MAX), Listing::Lacks);
        assert_eq!(listing_of(&[], 5), Listing::Unread);
    }

    /// KR-REQ-03.18: a login whose session the system does not have has ended, a login whose session
    /// the system has, or whose existence it cannot tell, is not known to have, and the list of
    /// sessions is asked only when the query itself leaves the question open.
    #[test]
    fn a_login_has_ended_only_when_the_system_has_no_such_session() {
        let never = || -> Listing { panic!("the list of sessions was asked after an answer") };
        // The error for a session that is not there, and a record, are answers.
        assert_eq!(
            asked_of(Query::Failed(Some(super::NO_SUCH_SESSION_ERROR)), never),
            Asked::NoSuchSession
        );
        let record = SessionRecord {
            logon_time: 133_900_000_000_000_000,
            remote: false,
        };
        assert_eq!(
            asked_of(Query::Record(record.clone()), never),
            Asked::Record(record)
        );

        // Any other failure, a failure with no error, and a reply with nothing readable in it
        // leave the question to the list: a number it lacks is not a session, a number it holds
        // or a list that could not be had leaves the login's end unknown.
        for query in [
            Query::Failed(Some(5)),
            Query::Failed(Some(1722)),
            Query::Failed(None),
            Query::Unreadable,
        ] {
            assert_eq!(
                asked_of(query.clone(), || Listing::Lacks),
                Asked::NoSuchSession,
                "{query:?}"
            );
            assert_eq!(
                asked_of(query.clone(), || Listing::Holds),
                Asked::Unanswered,
                "{query:?}"
            );
            assert_eq!(
                asked_of(query.clone(), || Listing::Unread),
                Asked::Unanswered,
                "{query:?}"
            );

            // What the host then reads: the login has ended, or it is not known to have.
            assert_eq!(
                presence_of(Some(5), asked_of(query.clone(), || Listing::Lacks)),
                Presence::Ended
            );
            assert_eq!(
                presence_of(Some(5), asked_of(query.clone(), || Listing::Holds)),
                Presence::Unknown
            );
            assert_eq!(
                presence_of(Some(5), asked_of(query.clone(), || Listing::Unread)),
                Presence::Unknown
            );
            // And a process in the session that cannot be asked about does not read itself as
            // gone, whatever the list says.
            for listing in [Listing::Holds, Listing::Lacks, Listing::Unread] {
                assert_eq!(
                    reading_of(5, asked_of(query.clone(), || listing)),
                    Reading::Unavailable
                );
            }
        }
    }

    /// KR-REQ-03.18: a process in a user session reads that session's login whatever rights its
    /// account has, with the session's logon time as the generation, and asking about the session
    /// by number says the same login is still there and a login with another logon time is not.
    #[cfg(windows)]
    #[test]
    fn a_process_in_a_user_session_reads_that_sessions_login_without_opening_any_process() {
        let session = kr_ipc::starter::current_session().expect("the process's own session");
        let reading = super::read_login(0);
        if session == 0 {
            assert_eq!(reading, Reading::None, "the service session has no desktop");
            return;
        }
        let Reading::Desktop(login) = reading else {
            panic!("a process in user session {session} reads {reading:?}, not its login");
        };
        assert_eq!(login.platform_session, Some(session.to_string()));
        assert!(login.is_desktop(), "{login:?}");
        assert!(login.anchor.is_none(), "{login:?}");
        let again = super::read_login(0);
        assert_eq!(
            again,
            Reading::Desktop(login.clone()),
            "the login does not move"
        );
        assert_eq!(
            super::named_presence(&session.to_string(), login.generation, 0),
            Presence::Present
        );
        assert_eq!(
            super::named_presence(
                &session.to_string(),
                login.generation.map(|logon| logon + 1),
                0
            ),
            Presence::Ended
        );

        // The system's list of sessions holds the session this process runs in. That is what makes
        // a number it lacks a session that is not there, and a number it holds one that is.
        let listed = super::logon::sessions();
        assert!(
            listed.contains(&session),
            "the system's list of sessions {listed:?} lacks the session {session} this process runs in"
        );
        assert_eq!(listing_of(&listed, session), Listing::Holds);

        // Numbers this case expects no session of the host to have. The first three the system
        // answers with the error that says there is no such session, and the others with another
        // error, which only the list of sessions settles. The case reads the list and fails, and
        // says so, if the host lists one of them, rather than passing without having shown
        // anything. None is 4294967295, which the system reads as the caller's own session.
        let nobody = [
            1_048_576_u32,
            123_456_789,
            2_147_483_647,
            1_000,
            4_096,
            65_535,
        ];
        for number in nobody {
            assert!(
                !listed.contains(&number),
                "this host lists a session {number}, so this case cannot show what it is for"
            );
            assert_eq!(
                super::logon::record(number),
                Asked::NoSuchSession,
                "session {number}, which nobody holds, is not a session of this host"
            );
            assert_eq!(
                super::named_presence(&number.to_string(), login.generation, 0),
                Presence::Ended,
                "session {number}, which nobody holds, is a login that has ended"
            );
        }
    }

    /// What a child of the case checks, with a stand-in named: the reader runs the stand-in for a
    /// `launchctl` command, and never the program it was given.
    #[test]
    #[ignore = "run by a child of the case with a stand-in named"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_reader_fixture_for_a_run_that_names_a_stand_in() {
        kr_ipc::testing::manager_stand_in::assert_runner_starts_the_stand_in(|program| {
            matches!(
                super::run(
                    program.to_str().expect("a path that is text"),
                    &["print", "gui/501"]
                ),
                super::Printed::Output(_)
            )
        });
    }

    /// What a child of the case checks, in a marked installation with the variable removed: the
    /// reader runs nothing.
    #[test]
    #[ignore = "run by a child of the case, copied into a marked folder, with the variable removed"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_reader_fixture_for_a_marked_installation_with_no_variable() {
        kr_ipc::testing::manager_stand_in::assert_runner_refuses_a_marked_installation_with_no_variable(
            |program| {
                !matches!(
                    super::run(program.to_str().expect("a path that is text"), &["print", "gui/501"]),
                    super::Printed::NotRun
                )
            },
        );
    }

    /// The desktop reader runs a run's stand-in in the place of `launchctl` and never the program
    /// it was given, and runs nothing in a marked installation whose run lost the variable, so that
    /// a run that names a stand-in never reads the account's own manager.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_desktop_reader_runs_the_stand_in_and_never_the_real_program() {
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = kr_ipc::testing::manager_stand_in::place_installation(folder.path());
        let named = kr_ipc::testing::manager_stand_in::run_fixture(
            concat!(
                module_path!(),
                "::the_reader_fixture_for_a_run_that_names_a_stand_in"
            ),
            Some(stand_in.as_os_str()),
            None,
        );
        assert!(
            named.passed,
            "the reader of a run that names a stand-in:\n{}",
            named.log
        );
        let marked = kr_ipc::testing::PrivateTempDir::create();
        let _ = kr_ipc::testing::manager_stand_in::place_installation(marked.path());
        let lost = kr_ipc::testing::manager_stand_in::run_fixture(
            concat!(
                module_path!(),
                "::the_reader_fixture_for_a_marked_installation_with_no_variable"
            ),
            None,
            Some(marked.path()),
        );
        assert!(
            lost.passed,
            "the reader of a marked installation with no variable:\n{}",
            lost.log
        );
    }

    /// What a child of the case checks when a stand-in is named whose program gives the stand-in's
    /// own answer for a domain that is not there: the reader finds no login.
    #[test]
    #[ignore = "run by a child of the case with a stand-in named"]
    #[cfg(target_os = "macos")]
    fn the_reader_fixture_for_the_stand_ins_answer_for_an_absent_domain() {
        assert_eq!(super::read_login(501), Reading::None);
    }

    /// The desktop reader takes the answer that the stand-in service manager gives for the graphical
    /// domain, its status and its text as the stand-in gives them, as the absence of a login and not
    /// as a reading it could not make.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_reader_takes_the_stand_ins_answer_for_an_absent_graphical_domain_as_no_login() {
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = kr_ipc::testing::manager_stand_in::place_installation(folder.path());
        let (status, said) = kr_manager_stand_in::absent_domain("gui/501");
        kr_ipc::testing::place_script(
            &stand_in,
            format!("#!/bin/sh\nprintf '%s' '{said}' >&2\nexit {status}\n"),
        );
        let run = kr_ipc::testing::manager_stand_in::run_fixture(
            concat!(
                module_path!(),
                "::the_reader_fixture_for_the_stand_ins_answer_for_an_absent_domain"
            ),
            Some(stand_in.as_os_str()),
            None,
        );
        assert!(
            run.passed,
            "the reader of the stand-in's answer for a domain that is not there:\n{}",
            run.log
        );
    }

    /// KR-REQ-03.29, S-6: a platform command that succeeds or fails is ended with the descendants it
    /// started, before the reading goes on.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_platform_command_leaves_no_descendant_running() {
        for (what, code) in [("a success", "0"), ("a failure", "3")] {
            let root = kr_ipc::testing::PrivateTempDir::create();
            let file = root.path().join("descendant.pid");
            let script = format!("/bin/sleep 120 & echo $! > \"$1\"; exit {code}");
            let printed = super::run(
                "/bin/sh",
                &["-c", &script, "sh", file.to_str().expect("text")],
            );
            assert_eq!(
                matches!(printed, super::Printed::Output(_)),
                code == "0",
                "{what}: the stand-in exited on its own"
            );
            let number = std::fs::read_to_string(&file)
                .expect("the stand-in wrote the number of what it started")
                .trim()
                .parse::<i32>()
                .expect("a process number");
            let gone =
                super::super::children::gone_within(number, std::time::Duration::from_secs(5));
            if !gone {
                // The case's own cleanup: a failure of it leaves nothing running.
                if let Some(pid) = rustix::process::Pid::from_raw(number) {
                    let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                }
            }
            assert!(
                gone,
                "{what}: process {number} is still there after the reading"
            );
        }
    }

    /// KR-REQ-03.29, S-8: a capture is read until the time of the reading runs out and no further:
    /// not at all where the time is gone at the start, and not to the end where it goes between two
    /// blocks.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_capture_is_read_only_while_the_time_of_the_reading_lasts() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let file = root.path().join("out");
        let printed = vec![b'x'; 200 * 1024];
        std::fs::write(&file, &printed).expect("the capture is written");
        assert_eq!(
            super::read_capture(&file, || false).as_deref(),
            Some(printed.as_slice()),
            "time left: the whole capture"
        );
        assert_eq!(
            super::read_capture(&file, || true),
            None,
            "time gone before the first block"
        );
        let asked = std::cell::Cell::new(0_u32);
        let gone_after_one_block = || {
            asked.set(asked.get() + 1);
            asked.get() > 1
        };
        assert_eq!(
            super::read_capture(&file, gone_after_one_block),
            None,
            "time gone between two blocks"
        );
    }

    /// KR-REQ-03.29, S-8: a reading that panics puts back the instant it found, so the thread that
    /// a pool reuses does not start every later reading out of time.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_reading_that_panics_leaves_the_threads_deadline_as_it_found_it() {
        let panicked = std::panic::catch_unwind(|| {
            super::within::<()>(std::time::Duration::from_millis(1), || {
                std::panic::resume_unwind(Box::new("a reading that failed"))
            })
        });
        assert!(panicked.is_err(), "the stand-in reading ended in a panic");
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            !super::reading_is_over(),
            "the instant of a reading that ended in a panic was left on the thread"
        );
    }

    /// KR-REQ-03.29, S-8: a command that was ended is waited for no longer than the reading has
    /// left, and no longer than its own collection bound where the reading has more.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_command_that_was_ended_is_waited_for_no_longer_than_the_reading_has_left() {
        use std::time::Duration;

        let collect = super::super::children::COLLECT;
        assert_eq!(
            super::collection_bound(),
            collect,
            "a reading with no deadline"
        );
        let near = super::within(Duration::from_millis(300), super::collection_bound);
        assert!(
            near <= Duration::from_millis(300),
            "a reading with 300 ms left waited {near:?} for a command"
        );
        let gone = super::within(Duration::ZERO, super::collection_bound);
        assert_eq!(gone, Duration::ZERO, "a reading whose time is gone");
        let far = super::within(Duration::from_secs(60), super::collection_bound);
        assert_eq!(far, collect, "a reading with much time left");
    }

    /// KR-REQ-03.29, S-8: the commands of a reading that has a deadline stop at it, whatever bound
    /// each has of its own, and a command that would start after it starts nothing.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_reading_with_a_deadline_stops_its_commands_at_it() {
        let started = std::time::Instant::now();
        let printed = super::within(std::time::Duration::from_millis(300), || {
            super::run("/bin/sleep", &["30"])
        });
        assert!(matches!(printed, super::Printed::NotRun));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1_500),
            "the command ran for {:?}, which is its own bound and not the reading's",
            started.elapsed()
        );
        let late = super::within(std::time::Duration::ZERO, || {
            super::run("/bin/sh", &["-c", "echo started"])
        });
        assert!(
            matches!(late, super::Printed::NotRun),
            "a command started after the reading's time was gone"
        );
        let after = super::run("/bin/sh", &["-c", "echo ready"]);
        assert!(
            matches!(after, super::Printed::Output(_)),
            "the deadline outlived the reading it was for"
        );
    }
}
