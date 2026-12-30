// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A plugin's own program, started once more: the only one that it can start.

use crate::api::{Error, Run};
use crate::files::{Failed, May, failed};
use crate::streams::{Source, Stream};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdout, Command};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};

/// Output that is still in the pipe when the program has ended is there at once.
const REST: Duration = Duration::from_millis(250);

/// The program that a plugin is for.
#[derive(Clone, Debug)]
pub struct Program {
    pub path: PathBuf,
    /// What comes before its own arguments: the script that Node runs.
    pub before: Vec<OsString>,
    /// What the plugin may give it, word for word.
    pub lines: Vec<Vec<String>>,
}

/// One that was started.
pub(crate) struct Running {
    child: Child,
    output: Option<ChildStdout>,
    tree: Arc<Tree>,
    /// Its exit code, if anybody knows it.
    ended: Option<Option<i32>>,
    limit: Option<AbortHandle>,
}

/// Starts it with these bytes as its input, if somebody still waits for it then. The stream has what
/// it prints.
pub fn start(
    may: &May,
    run: &Run,
    input: Vec<u8>,
    still: impl Fn() -> bool,
) -> Result<Stream, Failed> {
    let program = may.run.as_ref().filter(|program| program.lines.contains(&run.args));
    let program = program.ok_or_else(|| {
        let line = run.args.join(" ");
        (Error::NotAllowed, format!("its program can't be started with \"{line}\""))
    })?;
    let folder = may.read(&run.folder)?;
    let mut command = Command::new(&program.path);
    command.args(&program.before).args(&run.args).current_dir(folder);
    for name in &run.unset {
        match name.strip_suffix('*') {
            Some(start) => {
                let named = |name: &OsString| name.to_string_lossy().starts_with(start);
                let all = std::env::vars_os().map(|(name, _)| name);
                for name in all.filter(named) {
                    command.env_remove(name);
                }
            }
            None => {
                command.env_remove(name);
            }
        }
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    Tree::apart(&mut command);
    if !still() {
        return Err((Error::TimedOut, "the disk took too long".into()));
    }
    let mut child = command.spawn().map_err(|why| failed(&why))?;
    let tree = Arc::new(Tree::of(&child));
    if !tree.holds() && matches!(child.try_wait(), Ok(None)) {
        let _ = child.start_kill();
        return Err((Error::Failed, "nothing would end what it starts".into()));
    }
    if let Some(mut stdin) = child.stdin.take() {
        // It ends when the program does, or has read all of it.
        tokio::spawn(async move { stdin.write_all(&input).await });
    }
    let limit = (run.within > 0).then(|| {
        let tree = tree.clone();
        let within = Duration::from_millis(u64::from(run.within));
        let end = async move {
            sleep(within).await;
            tree.end();
        };
        tokio::spawn(end).abort_handle()
    });
    let output = child.stdout.take();
    let running = Running { child, output, tree, ended: None, limit };
    Ok(Stream::of(Source::Running(Box::new(running)), None))
}

impl Running {
    /// Waits for more output. Once there is none and the program has ended, gives its exit code.
    /// Dropping this loses nothing.
    pub async fn more(&mut self, to: &mut Vec<u8>) -> Option<Option<i32>> {
        to.reserve(64 * 1024);
        while let Some(output) = &mut self.output {
            if self.ended.is_some() {
                // Something that it left behind may still hold the pipe.
                if let Ok(Ok(1..)) = timeout(REST, output.read_buf(to)).await {
                    return None;
                }
                self.output = None;
                break;
            }
            tokio::select! {
                read = output.read_buf(to) => match read {
                    Ok(1..) => return None,
                    _ => self.output = None,
                },
                ended = self.child.wait() => self.end(ended.ok()),
            }
        }
        if self.ended.is_none() {
            let ended = self.child.wait().await.ok();
            self.end(ended);
        }
        Some(self.ended.flatten())
    }

    /// What it started ends with it.
    fn end(&mut self, ended: Option<ExitStatus>) {
        self.tree.end();
        self.ended = Some(ended.and_then(code));
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.tree.end();
        if let Some(limit) = &self.limit {
            limit.abort();
        }
    }
}

#[cfg(unix)]
fn code(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.code().or_else(|| status.signal().map(|signal| 128 + signal))
}

#[cfg(windows)]
fn code(status: ExitStatus) -> Option<i32> {
    status.code()
}

pub use tree::Tree;

#[cfg(unix)]
mod tree {
    use std::sync::atomic::{AtomicI32, Ordering};
    use tokio::process::{Child, Command};

    /// A process and all that it started, as its process group.
    pub struct Tree(AtomicI32);

    impl Tree {
        /// Puts the process that this command starts into a group of its own.
        pub fn apart(command: &mut Command) {
            command.process_group(0);
        }

        pub fn of(child: &Child) -> Tree {
            Tree(AtomicI32::new(child.id().and_then(|id| id.try_into().ok()).unwrap_or(0)))
        }

        /// Whether it can end anything.
        pub fn holds(&self) -> bool {
            self.0.load(Ordering::Relaxed) > 0
        }

        /// Ends all of it, once: later its number may be another's.
        pub fn end(&self) {
            let group = self.0.swap(0, Ordering::Relaxed);
            if group > 0 {
                // SAFETY: takes no pointer.
                unsafe { libc::killpg(group, libc::SIGKILL) };
            }
        }
    }
}

#[cfg(windows)]
mod tree {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::{Mutex, MutexGuard};
    use tokio::process::{Child, Command};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    /// A process and all that it started, as a job that ends when its handle is closed.
    pub struct Tree(Mutex<Option<OwnedHandle>>);

    impl Tree {
        /// Ctrl+C and windows are for programs that a person sees.
        pub fn apart(command: &mut Command) {
            command.creation_flags(CREATE_NO_WINDOW);
        }

        pub fn of(child: &Child) -> Tree {
            Tree(Mutex::new(job(child)))
        }

        fn job(&self) -> MutexGuard<'_, Option<OwnedHandle>> {
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        /// Whether it can end anything.
        pub fn holds(&self) -> bool {
            self.job().is_some()
        }

        /// Ends all of it, with the code that one ended by force has elsewhere.
        pub fn end(&self) {
            let job = self.job().take();
            if let Some(job) = job {
                // SAFETY: the job is ours and still open.
                unsafe { TerminateJobObject(job.as_raw_handle(), 137) };
            }
        }
    }

    fn job(child: &Child) -> Option<OwnedHandle> {
        let process = child.raw_handle()?;
        // SAFETY: a job with no name, which is ours once it was made. The limits are read during
        // the call.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let job = (!job.is_null()).then(|| OwnedHandle::from_raw_handle(job))?;
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            );
            let put = set != 0 && AssignProcessToJobObject(job.as_raw_handle(), process) != 0;
            put.then_some(job)
        }
    }
}
