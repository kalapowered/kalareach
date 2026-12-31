// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr hold`: the holder process itself. It takes its start record on stdin, lets go of whoever
//! started it, says on stdout how that went, and holds the terminal until the shell is gone.

use super::{close, pty, socket};
use crate::Start;
use crate::holder::{self, Facts, Holder, State, WINDOW_DUE};
use crate::proto::{Ended, Reads};
use kr_wire::TermSize;
use std::any::Any;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixListener;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, ExitCode};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long output that a program left behind may keep coming after the shell is gone.
const TAIL: Duration = Duration::from_millis(500);

pub fn run() -> ExitCode {
    close_what_we_were_handed();
    let mut record = Vec::new();
    let start = io::stdin()
        .read_to_end(&mut record)
        .and_then(|_| serde_json::from_slice::<Start>(&record).map_err(io::Error::other))
        .and_then(|start| detach().map(|()| start));
    match start.and_then(hold) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say(&format!("error: {e}"));
            ExitCode::FAILURE
        }
    }
}

/// Lets go of the window or service that started us: a process session of our own, no terminal, and
/// no folder that somebody might want to remove or eject.
fn detach() -> io::Result<()> {
    // SAFETY: the process has one thread, so the child has all of it. The parent leaves at once
    // without running anything, and whoever started us gets its exit.
    unsafe {
        match libc::fork() {
            -1 => return Err(io::Error::last_os_error()),
            0 => {}
            _ => libc::_exit(0),
        }
        if libc::setsid() < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    std::env::set_current_dir("/")
}

/// Whatever the starter had open stays with the starter. What this process opened itself closes on
/// exec and stays, such as the mark that its version of `kr` is in use.
fn close_what_we_were_handed() {
    // SAFETY: a descriptor without that flag came through exec, and nothing here owns it.
    unsafe {
        let most = libc::sysconf(libc::_SC_OPEN_MAX).clamp(256, 8192) as RawFd;
        for fd in 3..most {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
                libc::close(fd);
            }
        }
    }
}

fn hold(start: Start) -> io::Result<()> {
    // The lock says, for as long as this process lives, that it does.
    let Some((listener, _lock)) = socket::listen(&start.socket)? else {
        say("there");
        return Ok(());
    };
    let (pty, child) = match pty::open(&start).and_then(|pty| {
        let child = pty::shell(&start, &pty)?;
        Ok((pty, child))
    }) {
        Ok(started) => started,
        Err(e) => {
            socket::remove(&start.socket);
            let why = format!("can't start {}: {e}", start.shell.display());
            return Err(io::Error::new(e.kind(), why));
        }
    };
    let pty::Pty { master, slave, name } = pty;
    // The holder keeps no hand on the slave, so that the last program's exit is seen.
    drop(slave);

    let due = (start.from_window || start.own_window).then(|| Instant::now() + WINDOW_DUE);
    let size = if start.size.cols == 0 || start.size.rows == 0 {
        TermSize { cols: 80, rows: 24 }
    } else {
        start.size
    };
    let facts = Facts {
        session: start.session.clone(),
        version: crate::VERSION.into(),
        shell: child.id(),
        started_as: start.shell.to_string_lossy().into_owned(),
        tty: name.display().to_string(),
        started: holder::now(),
        from_window: start.from_window,
        own_window: start.own_window,
        socket: Some(start.socket.clone()),
    };
    let state = State::new(size, due);
    let shell = child.id() as i32;
    let program = super::procs::program(shell);
    let (tty, shells) = (name.clone(), start.shells);
    let system = System { master: master.try_clone()?, tty, shell, program, shells };
    let holder = Holder::new(state, Box::new(system), crate::random(), facts);
    let (told, tell) = pipe()?;
    holder.types(master.try_clone()?)?;
    accept(&holder, listener)?;
    watch(&holder, child, tell)?;
    read(&holder, master, told)?;

    say("ok");
    quiet()?;
    holder.keep();
    socket::remove(&start.socket);
    Ok(())
}

struct System {
    master: File,
    /// The terminal's name. It is opened for a moment to look at what waits in it: a hand on it
    /// all the time would hide that the last program has left.
    tty: PathBuf,
    shell: i32,
    /// What the shell ran as when it started.
    program: Option<String>,
    /// The names of shells.
    shells: Vec<String>,
}

impl System {
    /// What the session started with still runs there, or a shell that was put in its place.
    fn is_shell(&self) -> bool {
        super::procs::program(self.shell).is_some_and(|now| {
            // With or without a version.
            let name = now.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
            Some(&now) == self.program.as_ref() || self.shells.iter().any(|shell| shell == name)
        })
    }
}

impl holder::Pty for System {
    fn resize(&self, size: TermSize, pixels: (u16, u16)) {
        pty::set_size(self.master.as_raw_fd(), size, pixels);
    }

    fn front(&self) -> u32 {
        pty::front(self.master.as_raw_fd())
    }

    fn takes(&self, program: u32) -> bool {
        let front = self.front();
        front != 0 && super::procs::group(program) == Some(front)
    }

    fn shows(&self) -> bool {
        pty::shows(&self.tty)
    }

    fn unread(&self) -> usize {
        pty::unread(&self.tty)
    }

    // A moment, after which the holder looks for itself whether to go on.
    fn wait(&self, program: u32, _stopped: &dyn Fn() -> bool) {
        pty::wait(program);
    }

    fn drop_unread(&self) {
        pty::drop_unread(&self.tty);
    }

    fn line_mode(&self) -> bool {
        pty::line_mode(&self.tty)
    }

    fn reads(&self, how: Reads) -> bool {
        pty::reads(&self.tty, how)
    }

    fn printing(&self) -> bool {
        let mut ready =
            libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: a pointer to one of them. A look that fails counts as yes.
        unsafe { libc::poll(&mut ready, 1, 0) != 0 }
    }

    fn hold_back(&self, program: u32) -> Option<Box<dyn Any>> {
        // Only the session's own shell, and only when it started the program itself. A shell in
        // between is a job of the one before it, which takes the terminal back when it stops.
        if super::procs::parent(program) != u32::try_from(self.shell).ok() || !self.takes(program) {
            return None;
        }
        // `exec` can put a program where the shell was, which what it started may need to answer.
        let stopped = self.is_shell().then(|| Stopped::new(self.shell, program))??;
        Some(Box::new(stopped))
    }

    fn alone(&self) -> bool {
        let shell = self.shell;
        let others = super::procs::session(shell).iter().any(|process| process.pid != shell);
        // `exec` can put a program where the shell was.
        !others && self.is_shell()
    }

    fn hang_up(&self) -> Option<JoinHandle<()>> {
        let shell = self.shell;
        let thread = holder::spawn(move || close::hang_up(shell));
        // No room for a thread: here and now, then.
        thread.map_err(|_| close::hang_up(shell)).ok()
    }
}

/// A process that doesn't run until this is dropped, for as long as a phone's text may wait. Linux
/// also wakes it when the holder is gone and the terminal hangs up with it.
struct Stopped {
    shell: i32,
    /// The one that the text is for.
    #[cfg_attr(not(target_os = "macos"), expect(dead_code))]
    program: u32,
}

impl Stopped {
    fn new(shell: i32, program: u32) -> Option<Stopped> {
        // SAFETY: takes no pointer.
        (unsafe { libc::kill(shell, libc::SIGSTOP) } == 0).then(|| Stopped { shell, program })
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        // SAFETY: takes no pointer.
        unsafe { libc::kill(self.shell, libc::SIGCONT) };
        #[cfg(target_os = "macos")]
        self.look_again();
    }
}

#[cfg(target_os = "macos")]
impl Stopped {
    /// When a program stops, macOS doesn't wake the one that waits for it if that one is stopped
    /// itself, and bash keeps out the signal that says so: it would wait forever. A signal that it
    /// takes makes it look again. Only once the shell runs, because a later stop does wake it.
    fn look_again(&self) {
        let missed = || super::procs::stopped_in_front(self.program, self.shell);
        if missed() {
            // Time for another shell to be back at its prompt, which this signal would draw again.
            std::thread::sleep(Duration::from_millis(20));
            if missed() {
                // SAFETY: takes no pointer.
                unsafe { libc::kill(self.shell, libc::SIGWINCH) };
            }
        }
    }
}

fn accept(holder: &Arc<Holder>, listener: UnixListener) -> io::Result<()> {
    let holder = holder.clone();
    holder::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) if socket::same_user(&stream) => {
                    socket::keep_little(&stream);
                    let _ = holder.serve(stream);
                }
                Ok(_) => {}
                // Out of descriptors or memory. Those come back.
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    })
    .map(drop)
}

/// Waits for the shell, then tells the reader through the pipe.
fn watch(holder: &Arc<Holder>, mut shell: Child, mut tell: File) -> io::Result<()> {
    let holder = holder.clone();
    holder::spawn(move || {
        let status = shell.wait().ok();
        let ended = Ended {
            exit: status.and_then(|status| status.code()),
            signal: status.and_then(|status| status.signal()),
            ..Ended::default()
        };
        holder.shell_gone();
        // The reader takes what is left and then ends the session with this.
        let _ = tell.write_all(&serde_json::to_vec(&ended).unwrap_or_default());
        drop(tell);
        drop(holder);
    })
    .map(drop)
}

/// Puts everything the terminal prints into the ring, until the shell is gone.
fn read(holder: &Arc<Holder>, mut master: File, mut told: File) -> io::Result<()> {
    let holder = holder.clone();
    holder::spawn(move || {
        let mut buffer = vec![0; 64 * 1024];
        // False once no program has the terminal open any more.
        let mut open = true;
        let mut tail = None;
        loop {
            let wait = match tail {
                None => -1,
                // Gone quiet, or a program that stays behind keeps writing.
                Some(until) if Instant::now() < until => 50,
                Some(_) => break,
            };
            let terminal = if open { master.as_raw_fd() } else { -1 };
            let pipe = if tail.is_none() { told.as_raw_fd() } else { -1 };
            let [output, gone] = poll([terminal, pipe], wait);
            if gone {
                tail = Some(Instant::now() + TAIL);
                continue;
            }
            if output {
                holder.taking(true);
                match master.read(&mut buffer) {
                    Ok(n) if n > 0 => holder.output(&buffer[..n]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    _ => open = false,
                }
                holder.taking(false);
            } else if tail.is_some() {
                break;
            }
        }
        let mut ended = Vec::new();
        let _ = told.read_to_end(&mut ended);
        holder.end(serde_json::from_slice(&ended).unwrap_or_default());
    })
    .map(drop)
}

/// Waits until one of them can be read or has ended. A negative descriptor is left out.
fn poll(fds: [RawFd; 2], wait: i32) -> [bool; 2] {
    let mut polled = fds.map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
    // SAFETY: a pointer to two of them.
    unsafe { libc::poll(polled.as_mut_ptr(), 2, wait) };
    polled.map(|poll| poll.revents != 0)
}

fn pipe() -> io::Result<(File, File)> {
    let mut fds = [0; 2];
    // SAFETY: a pointer to the two descriptors that the call fills in, which the files then own.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let ends = (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1]));
        pty::close_on_exec(fds[0])?;
        pty::close_on_exec(fds[1])?;
        Ok(ends)
    }
}

/// The one line that whoever started us waits for.
fn say(line: &str) {
    let mut out = io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// From here on nobody hears us, and we hold on to nobody's pipe or terminal.
fn quiet() -> io::Result<()> {
    let nothing = OpenOptions::new().read(true).write(true).open("/dev/null")?;
    for fd in 0..3 {
        // SAFETY: takes no pointer.
        if unsafe { libc::dup2(nothing.as_raw_fd(), fd) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
