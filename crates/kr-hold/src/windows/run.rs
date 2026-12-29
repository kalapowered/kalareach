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
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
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
        tty: String::new(),
        started: holder::now(),
        from_window: start.from_window,
        own_window: start.own_window,
        // A pipe is there for as long as its holder is.
        socket: None,
    };
    let closed = Arc::new(AtomicBool::new(false));
    let system = System { console: console.clone(), shell: pid, closed: closed.clone() };
    let holder = Holder::new(State::new(size, due), Box::new(system), crate::random(), facts);
    holder.types(typed)?;
    accept(&holder, listener)?;
    let last = Arc::new(AtomicU64::new(holder::now()));
    let (code, ended) = mpsc::channel();
    watch(&holder, console, shell, closed, last.clone(), code)?;
    let title = FirstTitle::of(&start.shell);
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
    // PowerShell would greet the person again in the same window.
    let name = start.shell.file_stem().map(OsStr::to_ascii_lowercase);
    let powershell = name.is_some_and(|name| name == "pwsh" || name == "powershell");
    let args: &[&OsStr] = if powershell { &[OsStr::new("-NoLogo")] } else { &[] };
    // The folder may be gone. A shell in the wrong folder beats no shell.
    let home = start.var("USERPROFILE").map(PathBuf::from);
    let folder = [Some(start.folder.clone()), home]
        .into_iter()
        .flatten()
        .find(|folder| folder.is_dir())
        .unwrap_or_else(|| r"C:\".into());
    console.spawn(&start.shell, args, &env, &folder)
}

struct System {
    console: Arc<Pseudoconsole>,
    shell: u32,
    /// Somebody asked to close the session.
    closed: Arc<AtomicBool>,
}

impl holder::Pty for System {
    fn resize(&self, size: TermSize, _pixels: (u16, u16)) {
        self.console.resize(size);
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
    fn wait(&self, program: u32) {
        // SAFETY: no pointers.
        let Ok(process) = owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, program) }) else {
            return;
        };
        // SAFETY: a handle that lives through the call.
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 1) } == WAIT_OBJECT_0 {
            console::flush(self.shell);
        }
    }

    fn unread(&self) -> usize {
        console::unread(self.shell)
    }

    // The console host takes what we write from a pipe and makes keys of it. Until it has, there is
    // nothing to count. A quick program may have taken them again before we look.
    fn arrived(&self) {
        let until = Instant::now() + ARRIVES;
        while console::unread(self.shell) == 0 && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn drop_unread(&self) {
        console::flush(self.shell);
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

/// Puts everything the pseudoconsole prints into the ring, until it ends.
fn read(
    holder: &Arc<Holder>,
    mut printed: File,
    mut title: FirstTitle,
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
                    holder.output(&title.strip(&buffer[..n]));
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

/// The pseudoconsole starts by naming the window after the shell's file, which would replace the
/// title that the window had. It is left out, once.
struct FirstTitle {
    file: String,
    /// How much output has been looked at.
    seen: usize,
}

impl FirstTitle {
    fn of(shell: &Path) -> FirstTitle {
        let file = shell.file_name().map(|name| name.to_string_lossy().to_lowercase());
        FirstTitle { file: file.unwrap_or_default(), seen: 0 }
    }

    fn strip<'a>(&mut self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        const OPEN: &[u8] = b"\x1b]0;";
        if self.seen > 16 * 1024 {
            return Cow::Borrowed(bytes);
        }
        self.seen += bytes.len();
        let Some(from) = bytes.windows(OPEN.len()).position(|part| part == OPEN) else {
            return Cow::Borrowed(bytes);
        };
        let Some(length) = bytes[from..].iter().position(|&byte| byte == 7) else {
            return Cow::Borrowed(bytes);
        };
        let text = String::from_utf8_lossy(&bytes[from + OPEN.len()..from + length]).to_lowercase();
        if !text.ends_with(&self.file) {
            return Cow::Borrowed(bytes);
        }
        self.seen = usize::MAX / 2;
        Cow::Owned([&bytes[..from], &bytes[from + length + 1..]].concat())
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
    use super::FirstTitle;
    use std::path::Path;

    #[test]
    fn only_the_shells_own_first_title_is_left_out() {
        let mut title = FirstTitle::of(Path::new(r"C:\Windows\System32\cmd.exe"));
        let out = title.strip(b"a\x1b]0;C:\\WINDOWS\\SYSTEM32\\cmd.exe\x07b");
        assert_eq!(&*out, b"ab");
        let later = b"\x1b]0;C:\\Windows\\System32\\cmd.exe\x07";
        assert_eq!(&*title.strip(later), later);
        let mut title = FirstTitle::of(Path::new("pwsh.exe"));
        let mine = b"\x1b]0;my own\x07";
        assert_eq!(&*title.strip(mine), mine);
    }
}
