// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A plugin's own program, started once more: the only one that it can start.

use crate::api::{Error, Run};
use crate::files::{Failed, May, failed, is_in};
use crate::streams::{Source, Stream};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::OwnedSemaphorePermit;
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep, timeout_at};

/// Output that is still in the pipe when the program has ended is there at once, and no pipe holds
/// more than this.
const REST: Duration = Duration::from_millis(250);
const HOLDS: usize = 1 << 20;

/// Variables of a program and their values. The host can add to them while an instance runs, and
/// what is started from then on has them.
pub type Settings = Arc<Mutex<BTreeMap<String, String>>>;

/// The program that a plugin is for.
#[derive(Clone, Debug)]
pub struct Program {
    pub path: PathBuf,
    /// What comes before its own arguments: the script that Node runs.
    pub before: Vec<OsString>,
    /// Variables that it gets with other values than we have.
    pub set: Settings,
    /// What the plugin may give it, word for word.
    pub lines: Vec<Vec<String>>,
}

/// One that was started.
pub(crate) struct Running {
    child: Child,
    output: Option<ChildStdout>,
    tree: Arc<Tree>,
    ended: Option<Ended>,
    limit: Option<AbortHandle>,
}

struct Ended {
    /// If anybody knows it.
    code: Option<i32>,
    /// How long to wait for the rest of its output, and how much of that there can be.
    until: Instant,
    rest: usize,
}

/// Starts it with these bytes as its input, if somebody still waits for it then. The stream has what
/// it prints. The room for the input is free again once it has read that.
pub fn start(
    may: &May,
    run: &Run,
    (input, room): (Vec<u8>, OwnedSemaphorePermit),
    still: impl Fn() -> bool,
) -> Result<Stream, Failed> {
    let program = may.run.as_ref().filter(|program| program.lines.contains(&run.args));
    let program = program.ok_or_else(|| {
        let line = run.args.join(" ");
        (Error::NotAllowed, format!("its program can't be started with \"{line}\""))
    })?;
    let folder = may.read(&run.folder)?;
    // Programs take settings from the folder that they start in, and some name what to run: with its
    // own files there, a plugin could have more done than the lines here say.
    if is_in(&folder, &may.own).map_err(|why| failed(&why))? {
        return Err((Error::NotAllowed, "its program can't be started in its own folder".into()));
    }
    let mut command = Command::new(&program.path);
    command.args(&program.before).args(&run.args).current_dir(folder);
    command.envs(&*program.set.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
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
    // One that has ended already needs nobody to end it.
    if !tree.holds() && !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.start_kill();
        return Err((Error::Failed, "nothing would end what it starts".into()));
    }
    if let Some(mut stdin) = child.stdin.take() {
        // It ends when the program does, or has read all of it.
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            drop((input, room));
        });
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
            if let Some(ended) = &mut self.ended {
                // Something that it left behind may still hold the pipe, or write to it for ever.
                if ended.rest > 0
                    && let Ok(Ok(some @ 1..)) = timeout_at(ended.until, output.read_buf(to)).await
                {
                    ended.rest = ended.rest.saturating_sub(some);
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
        Some(self.ended.as_ref().and_then(|ended| ended.code))
    }

    /// What it started ends with it.
    fn end(&mut self, ended: Option<ExitStatus>) {
        self.tree.end();
        let (code, until) = (ended.and_then(code), Instant::now() + REST);
        self.ended = Some(Ended { code, until, rest: HOLDS });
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
