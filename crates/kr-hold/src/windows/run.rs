// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr hold`: the holder process itself. It takes its start record on stdin, says on stdout how
//! that went, lets go of whoever started it, and holds the pseudoconsole until the shell is gone.

use super::conpty::Pseudoconsole;
use super::console;
use super::pipe::Listener;
use super::sys::owned;
use crate::Start;
use crate::holder::{self, Facts, Holder, State, WINDOW_DUE};
use crate::proto::Ended;
use kr_wire::TermSize;
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    TerminateProcess, WaitForSingleObject,
};

/// How long output may keep coming after the shell is gone, and how long it has to be quiet for
/// that to be all of it.
const TAIL: Duration = Duration::from_millis(500);
const QUIET: Duration = Duration::from_millis(50);
/// What closing a session gives its programs before they are ended.
const GRACE: Duration = Duration::from_secs(3);
/// How long the console host may take to make keys of what was written to it, before we count them.
/// Nothing says when it has, and a quick program takes them before we see any.
const ARRIVES: Duration = Duration::from_millis(50);

pub fn run() -> ExitCode {
    console::keep_running();
    let mut record = Vec::new();
    let start = io::stdin()
        .read_to_end(&mut record)
        .and_then(|_| serde_json::from_slice::<Start>(&record).map_err(io::Error::other));
    match start.and_then(hold) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say(&format!("error: {e}"));
            ExitCode::FAILURE
        }
    }
}

fn hold(start: Start) -> io::Result<()> {
    let Some(listener) = Listener::bind(&start.socket)? else {
        say("there");
        return Ok(());
    };
    let size = if start.size.cols == 0 || start.size.rows == 0 {
        TermSize { cols: 80, rows: 24 }
    } else {
        start.size
    };
    // The socket path is "<kr's folder>\run\s\<session>".
    let root = start.socket.ancestors().nth(3).ok_or(io::ErrorKind::InvalidInput)?;
    let (console, typed, printed) = Pseudoconsole::open(root, size)?;
    let console = Arc::new(console);
    let (shell, pid) = shell(&console, &start).map_err(|e| {
        io::Error::new(e.kind(), format!("can't start {}: {e}", start.shell.display()))
    })?;
    // Where other systems have the socket, so that the sessions can be listed.
    let folder = start.socket.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(folder)?;
    std::fs::write(&start.socket, std::process::id().to_string())?;

    let due = (start.from_window || start.own_window).then(|| Instant::now() + WINDOW_DUE);
    let facts = Facts {
        session: start.session.clone(),
        version: crate::VERSION.into(),
        shell: pid,
        started_as: start.shell.to_string_lossy().into_owned(),
        tty: String::new(),
        started: holder::now(),
        from_window: start.from_window,
        own_window: start.own_window,
        // The pipe itself is there for as long as its holder is, but nobody looks for one that has
        // no file.
        socket: Some(start.socket.clone()),
    };
    let closed = Arc::new(AtomicBool::new(false));
    let system = System {
        console: console.clone(),
        shell: pid,
        closed: closed.clone(),
        sizes: Arc::default(),
    };
    let holder = Holder::new(State::new(size, due), Box::new(system), crate::random(), facts);
    holder.types(Keys(typed))?;
    accept(&holder, listener)?;
    let last = Arc::new(AtomicU64::new(holder::now()));
    let (code, ended) = mpsc::channel();
    watch(&holder, console, shell, closed, last.clone(), code)?;
    let title = ShellTitle::of(&start);
    read(&holder, printed, title, last, ended)?;

    say("ok");
    quiet()?;
    holder.keep();
    let _ = std::fs::remove_file(start.socket.with_extension("pipe"));
    let _ = std::fs::remove_file(&start.socket);
    Ok(())
}

/// The shell in the pseudoconsole.
fn shell(console: &Pseudoconsole, start: &Start) -> io::Result<(OwnedHandle, u32)> {
    let ours = |name: &OsString| {
        name.eq_ignore_ascii_case("KR_SESSION") || name.eq_ignore_ascii_case("KR_TTY")
    };
    let mut env: Vec<(OsString, OsString)> =
        start.env.iter().filter(|(name, _)| !ours(name)).cloned().collect();
    env.push(("KR_SESSION".into(), start.session.clone().into()));
    let args: Vec<&OsStr> = start.args.iter().map(OsString::as_os_str).collect();
    // The folder may be gone. A shell in the wrong folder beats no shell.
    let home = start.var("USERPROFILE").map(PathBuf::from);
    let folder = [Some(start.folder.clone()), home]
        .into_iter()
        .flatten()
        .find(|folder| folder.is_dir())
        .unwrap_or_else(|| r"C:\".into());
    console.spawn(&start.shell, &args, &env, &folder)
}

struct System {
    console: Arc<Pseudoconsole>,
    shell: u32,
    /// Somebody asked to close the session.
    closed: Arc<AtomicBool>,
    sizes: Arc<Sizes>,
}

/// The new sizes that the console host is told. Keys wait until the console has the last one, but
/// not longer than `RESIZES`: it may never get it, as when a program sets a size of its own.
#[derive(Default)]
struct Sizes(Mutex<(u64, Option<Instant>)>);

impl Sizes {
    fn lock(&self) -> MutexGuard<'_, (u64, Option<Instant>)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The host is told another one. Its number.
    fn told(&self, now: Instant) -> u64 {
        let still = self.settling(now);
        let mut sizes = self.lock();
        sizes.0 += 1;
        if !still {
            sizes.1 = Some(now);
        }
        sizes.0
    }

    fn last(&self) -> u64 {
        self.lock().0
    }

    /// The console has it. If the host was told another one since, that one counts.
    fn taken(&self, number: u64) {
        let mut sizes = self.lock();
        if sizes.0 == number {
            sizes.1 = None;
        }
    }

    fn settling(&self, now: Instant) -> bool {
        self.lock().1.is_some_and(|since| now.duration_since(since) < console::RESIZES)
    }
}

impl holder::Pty for System {
    // The bash of Git for Windows, and what else uses Cygwin, often loses the first key after a new
    // size, however much later that comes. So something else goes in first, once the size is there,
    // and keys wait for that.
    fn resize(&self, size: TermSize, _pixels: (u16, u16)) {
        let number = self.sizes.told(Instant::now());
        self.console.resize(size);
        let (sizes, shell) = (self.sizes.clone(), self.shell);
        let settle = move || {
            console::settle(shell, size, &|| sizes.last() == number);
            sizes.taken(number);
        };
        if holder::spawn(settle).is_err() {
            self.sizes.taken(number);
        }
    }

    fn settling(&self) -> bool {
        self.sizes.settling(Instant::now())
    }

    fn front(&self) -> u32 {
        console::front(self.shell)
    }

    // Windows has no group in front, so this goes by who uses the console and who started whom.
    fn takes(&self, program: u32) -> bool {
        // SAFETY: no pointers.
        let Ok(process) = owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, program) }) else {
            return false;
        };
        // SAFETY: a handle that lives through the call.
        let runs = || unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT };
        // First and quickly, whether it still runs: what it left has to be gone before a shell
        // behind it reads. And again, as it may have ended while we looked who is in front.
        runs() && console::reads(self.shell, program) && runs()
    }

    // Thrown away here and now: the shell that waited for this program reads as soon as it ends.
    fn wait(&self, program: u32, stopped: &dyn Fn() -> bool) {
        self.follow(program, Duration::ZERO, &|_| stopped());
    }

    // ConPTY can't tell, and no password is asked for there.
    fn shows(&self) -> bool {
        false
    }

    fn unread(&self) -> usize {
        console::unread(self.shell)
    }

    // The console host takes what we write from a pipe and makes keys of it. Until it has, there is
    // nothing to count. A quick program may have taken them again before we look.
    fn arrived(&self, program: u32, stopped: &dyn Fn(usize) -> bool) {
        self.follow(program, ARRIVES, stopped);
    }

    fn drop_unread(&self) {
        console::flush(self.shell);
    }

    fn take_back(&self, typed: &[u8]) -> bool {
        let taken = console::take(self.shell);
        std::str::from_utf8(typed).is_ok_and(|typed| typed.encode_utf16().eq(taken))
    }

    fn alone(&self) -> bool {
        console::alone(self.shell)
    }

    fn hang_up(&self) -> Option<thread::JoinHandle<()>> {
        self.closed.store(true, Ordering::SeqCst);
        let (console, shell) = (self.console.clone(), self.shell);
        let end = move || {
            // Handles, so that a number that Windows gives to a new process is never hit.
            let mut users = console::users(shell).unwrap_or_default();
            users.push(shell);
            let processes: Vec<OwnedHandle> = users
                .into_iter()
                // SAFETY: no pointers.
                .filter_map(|id| {
                    owned(unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, id) })
                        .ok()
                })
                .collect();
            // Everything on the console hears that its window was closed.
            console.close();
            let until = Instant::now() + GRACE;
            for process in processes {
                let left = until.saturating_duration_since(Instant::now()).as_millis() as u32;
                // SAFETY: a handle that lives. A process that doesn't go is ended.
                unsafe {
                    if WaitForSingleObject(process.as_raw_handle(), left) != WAIT_OBJECT_0 {
                        TerminateProcess(process.as_raw_handle(), 1);
                    }
                }
            }
        };
        // Without a thread it is done here, and the holder stands still for it.
        holder::spawn(end.clone()).map_err(|_| end()).ok()
    }
}

impl System {
    fn follow(&self, program: u32, arrives: Duration, stopped: &dyn Fn(usize) -> bool) {
        // SAFETY: no pointers.
        let process = owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, program) });
        if let Ok(process) = process {
            console::follow(self.shell, &process, arrives, stopped);
        }
    }
}

fn accept(holder: &Arc<Holder>, mut listener: Listener) -> io::Result<()> {
    let holder = holder.clone();
    holder::spawn(move || {
        loop {
            match listener.accept() {
                Ok(stream) => {
                    let _ = holder.serve(stream);
                }
                // Out of handles or memory. Those come back.
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    })
    .map(drop)
}

/// Waits for the shell, lets the last output through, and closes the pseudoconsole, which ends the
/// output.
fn watch(
    holder: &Arc<Holder>,
    console: Arc<Pseudoconsole>,
    shell: OwnedHandle,
    closed: Arc<AtomicBool>,
    last: Arc<AtomicU64>,
    code: mpsc::Sender<Option<i32>>,
) -> io::Result<()> {
    let holder = holder.clone();
    holder::spawn(move || {
        let mut exit = 0;
        // SAFETY: a handle that lives, and a pointer to the code.
        let known = unsafe {
            WaitForSingleObject(shell.as_raw_handle(), INFINITE);
            GetExitCodeProcess(shell.as_raw_handle(), &mut exit) != 0
        };
        holder.shell_gone();
        let gone = Instant::now();
        let recent = || holder::now().saturating_sub(last.load(Ordering::Relaxed));
        while gone.elapsed() < QUIET
            || (gone.elapsed() < TAIL && recent() < QUIET.as_millis() as u64)
        {
            thread::sleep(Duration::from_millis(10));
        }
        // How a shell ends whose session was closed says nothing about the shell.
        let _ = code.send((known && !closed.load(Ordering::SeqCst)).then_some(exit as i32));
        console.close();
    })
    .map(drop)
}

/// The pseudoconsole keeps a lone Escape until more input comes, as it may start a sequence: a
/// phone's Esc would do nothing until the next key. So it is sent the way Windows Terminal sends a
/// key, as down and up.
struct Keys<W>(W);

const ESCAPE: &[u8] = b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_";

impl<W: Write> Write for Keys<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes == b"\x1b" {
            self.0.write_all(ESCAPE)?;
            return Ok(1);
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Puts everything the pseudoconsole prints into the ring, until it ends.
fn read(
    holder: &Arc<Holder>,
    mut printed: File,
    mut title: ShellTitle,
    last: Arc<AtomicU64>,
    ended: mpsc::Receiver<Option<i32>>,
) -> io::Result<()> {
    let holder = holder.clone();
    holder::spawn(move || {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            match printed.read(&mut buffer) {
                Ok(n) if n > 0 => {
                    last.store(holder::now(), Ordering::Relaxed);
                    holder.output(&title.rewrite(&buffer[..n]));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                _ => break,
            }
        }
        let exit = ended.recv().unwrap_or_default();
        holder.end(Ended { exit, ..Ended::default() });
    })
    .map(drop)
}

/// The titles that name the window after the shell's file. The pseudoconsole starts with one, and a
/// shell may put it back after every program that it runs. The first is left out, so that the window
/// keeps the title it had; the later ones say the shell's name instead of its path.
struct ShellTitle {
    file: String,
    /// Without one the titles stay as they are.
    name: Option<String>,
    /// Whether the first one has passed.
    started: bool,
}

impl ShellTitle {
    fn of(start: &Start) -> ShellTitle {
        let file = start.shell.file_name().map(|name| name.to_string_lossy().to_lowercase());
        let (file, name) = (file.unwrap_or_default(), start.title.clone());
        ShellTitle { file, name, started: false }
    }

    fn rewrite<'a>(&mut self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        const OPEN: &[u8] = b"\x1b]0;";
        let Some(name) = &self.name else { return Cow::Borrowed(bytes) };
        let mut out = Vec::new();
        let (mut done, mut at) = (0, 0);
        while let Some(from) = bytes[at..].windows(OPEN.len()).position(|part| part == OPEN) {
            let from = at + from;
            let Some(length) = bytes[from..].iter().position(|&byte| byte == 7) else { break };
            at = from + length + 1;
            let title = String::from_utf8_lossy(&bytes[from + OPEN.len()..from + length]);
            if !title.to_lowercase().ends_with(&self.file) {
                continue;
            }
            out.extend_from_slice(&bytes[done..from]);
            if std::mem::replace(&mut self.started, true) {
                out.extend_from_slice(OPEN);
                out.extend_from_slice(name.as_bytes());
                out.push(7);
            }
            done = at;
        }
        if done == 0 {
            return Cow::Borrowed(bytes);
        }
        out.extend_from_slice(&bytes[done..]);
        Cow::Owned(out)
    }
}

/// The one line that whoever started us waits for.
fn say(line: &str) {
    let mut out = io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// From here on nobody hears us, and we hold on to nobody's pipe.
fn quiet() -> io::Result<()> {
    let nothing = File::options().read(true).write(true).open("NUL")?;
    let nothing = OwnedHandle::from(nothing);
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: the handle that was there is closed after NUL has taken its place.
        unsafe {
            let old = GetStdHandle(which);
            SetStdHandle(which, nothing.as_raw_handle());
            if !old.is_null() {
                CloseHandle(old);
            }
        }
    }
    // It stays open for as long as the process.
    std::mem::forget(nothing);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ESCAPE, Keys, ShellTitle, Sizes};
    use crate::Start;
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    #[test]
    fn keys_wait_for_the_last_new_size_and_not_for_ever() {
        let (sizes, start) = (Sizes::default(), Instant::now());
        let at = |milliseconds| start + Duration::from_millis(milliseconds);
        assert!(!sizes.settling(at(0)));
        let first = sizes.told(at(0));
        let second = sizes.told(at(900));
        sizes.taken(first);
        assert!(sizes.settling(at(950)));
        // The console never gets the second one.
        assert!(!sizes.settling(at(1000)));
        let third = sizes.told(at(5000));
        assert!(sizes.settling(at(5010)));
        sizes.taken(second);
        assert!(sizes.settling(at(5020)));
        sizes.taken(third);
        assert!(!sizes.settling(at(5030)));
    }

    #[test]
    fn a_lone_escape_goes_in_as_a_key_and_anything_else_as_it_is() {
        let mut keys = Keys(Vec::new());
        for typed in [b"\x1b".as_slice(), b"\x1b[A", b"a\x1b", b"\x1b"] {
            keys.write_all(typed).unwrap();
        }
        assert_eq!(keys.0, [ESCAPE, b"\x1b[A", b"a\x1b", ESCAPE].concat());
    }

    #[test]
    fn a_title_that_is_the_shells_path_is_left_out_and_then_named() {
        let title = |shell: &str, name: &str| {
            let (shell, title) = (shell.into(), Some(name.to_owned()));
            ShellTitle::of(&Start { shell, title, ..Start::default() })
        };
        let mut cmd = title(r"C:\Windows\System32\cmd.exe", "Command Prompt");
        let out = cmd.rewrite(b"a\x1b]0;C:\\WINDOWS\\SYSTEM32\\cmd.exe\x07b");
        assert_eq!(&*out, b"ab");
        let later = b"c\x1b]0;C:\\Windows\\System32\\cmd.exe\x07d\x1b]0;my own\x07";
        assert_eq!(&*cmd.rewrite(later), b"c\x1b]0;Command Prompt\x07d\x1b]0;my own\x07");
        let mine = b"\x1b]0;my own\x07";
        assert_eq!(&*title("pwsh.exe", "PowerShell").rewrite(mine), mine);
    }
}
