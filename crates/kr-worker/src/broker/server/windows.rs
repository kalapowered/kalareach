//! The application server on Windows: a process in a job of its own, started inside the session's
//! job, on pipes the runtime reads and writes.
//!
//! **Starting.** The executable is read through one held file, which nothing can rename, write or
//! delete while it is held, hashed once, and must be the one a signed record names. The server
//! runs in the environment the launcher presented less the two variables that name the launch, in
//! a job of its own that ends what it holds when its last handle closes, and in the session's job:
//! a session whose job has gone starts no server. Its three standard streams are private overlapped
//! pipes. The process the kernel started is read at once and shown to have been created from the
//! held file, and its job is kept (see [`crate::windows::job::keep_agent`]). From the moment it
//! exists it is held by a guard: if nothing retires it, dropping it ends its job, and a start that
//! is given up while the process is being created ends what that creates itself.
//!
//! **Ending.** The server's job holds the server and every process a descendant of it created as
//! its own child, so the ending is of the job: the input is closed, the job is waited for until the
//! window is over to be empty (not only for the server to be gone: a command that is ending after
//! the input closed is not forced early), and then terminated, and the job is read until it is
//! empty or the time a forced process has to be gone is over. The system ends the processes of a
//! terminated job on its own time, so a job can read empty while the server's own process still
//! reads as running: the server is waited for, on the process itself, until the same moment, and
//! is reported alive only if it is still running then. The steps and their order are
//! [`super::end_tree`]'s, which a case runs over a tree that is a script; here the tree is the job.
//! There is no request to terminate on Windows, so a server that ignores the end of its input is
//! ended by force when the window is over, and the ending never ends a process the server's job
//! does not hold.
//!
//! **A limit.** The job holds no process that a service creates on a descendant's behalf, and none
//! that a descendant creates under a parent outside the job. A process in the job that runs as the
//! same person can put another process of that person into a job below the server's, since a
//! process in no job can join any job; the ending then ends that process too. That is no power the
//! member lacked: it can end that process itself.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kr_ipc::identity::{START_VALUE_UNREAD, started_process_identity};
use kr_protocol::identity::ProcessStartIdentity;
use tokio::io::AsyncReadExt as _;
use tokio::net::windows::named_pipe::NamedPipeServer;

use super::{
    Emptiness, Ended, Input, Member, Owned, Retirement, ServerSpec, Tail, Tree, WITHHELD_VARIABLES,
    end_tree,
};
use crate::broker::image::{HashedFiles, read_holding, show_image};
use crate::windows::job::{AgentJob, MemberReading, holding, keep_agent, release_agent};
use crate::windows::launch::{Child, Environment, Spec, Stdio, start};

/// What the server's input is made of: this worker's end of a private pipe.
pub type InputPipe = NamedPipeServer;

/// What the server's output is made of: this worker's end of a private pipe.
pub type Output = NamedPipeServer;

/// What a started server is shown against: the file that was hashed, held open.
#[derive(Debug)]
pub(crate) struct Unshown {
    held: std::fs::File,
}

/// Gives up a start when the future that awaits it is dropped: the blocking call that creates the
/// process cannot be cancelled, so it is told, and ends what it made.
struct GivenUp(Arc<AtomicBool>);

impl Drop for GivenUp {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// An application server a session started.
#[derive(Debug)]
pub struct Server {
    identity: ProcessStartIdentity,
    job: Arc<AgentJob>,
    process: Arc<Mutex<Child>>,
    input: Input,
    output: Mutex<Option<Output>>,
    errors: Arc<Tail>,
    retired: AtomicBool,
}

impl Server {
    /// Starts the server `spec` names, inside the job of the session whose root shell is
    /// `session_root`.
    ///
    /// # Errors
    ///
    /// Returns why nothing was started, or why what started was ended again: the session's job has
    /// gone, the executable could not be read or is not the one the record names, the process could
    /// not be started or read once started, or it was not created from the file that was hashed.
    pub async fn start(spec: &ServerSpec<'_>, session_root: u32) -> Result<Self, String> {
        let (server, unshown) =
            Self::spawn(spec, Arc::new(HashedFiles::default()), session_root).await?;
        server.show(unshown).await?;
        Ok(server)
    }

    /// Starts the server `spec` names, reading the executable through `cache`, which holds what
    /// was read of it already while it is unchanged, and returns it before it is shown to have
    /// been created from the file that was hashed.
    ///
    /// The process exists when this returns, and its job is kept, so a caller that puts the server
    /// where its ending finds it, and has it recorded, before it awaits [`Server::show`] leaves no
    /// moment in which the server runs and nothing would end it and what it starts.
    ///
    /// # Errors
    ///
    /// Returns why nothing was started: the session's job has gone, the executable could not be
    /// read or is not the one the record names, or the process could not be started or read once
    /// started.
    pub(crate) async fn spawn(
        spec: &ServerSpec<'_>,
        cache: Arc<HashedFiles>,
        session_root: u32,
    ) -> Result<(Self, Unshown), String> {
        if !spec.executable.is_absolute() {
            return Err(format!(
                "{} is not an absolute path, so no server was started",
                spec.executable.display()
            ));
        }
        let environment = Environment::from_pairs(spec.presented)
            .map_err(|why| format!("the environment presented cannot be given to a server: {why}"))?
            .without(&WITHHELD_VARIABLES);
        let session = holding(session_root).ok_or_else(|| {
            "the session's job has gone, so the server a session holds was not started".to_owned()
        })?;
        let path = spec.executable.to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let (hashed, held) = {
            let (path, stop) = (path.clone(), Arc::clone(&stop));
            tokio::task::spawn_blocking(move || read_holding(&path, &cache, &stop))
                .await
                .map_err(|error| format!("the executable could not be read: {error}"))??
        };
        if &hashed.digest != spec.digest {
            return Err(format!(
                "{} is not the executable the signed record names, so no server was started",
                spec.executable.display()
            ));
        }
        let job = Arc::new(
            AgentJob::create_owning()
                .map_err(|error| format!("the server's job could not be made: {error}"))?,
        );
        let cancelled = Arc::new(AtomicBool::new(false));
        let _given_up = GivenUp(Arc::clone(&cancelled));
        let (mut child, held) = {
            let arguments = spec.arguments.to_vec();
            let directory = spec.directory.to_path_buf();
            let job = Arc::clone(&job);
            let cancelled = Arc::clone(&cancelled);
            tokio::task::spawn_blocking(move || {
                // This closure owns `held` (it is returned with the process): the future that
                // awaits it can be dropped while the pipes are made, and a file nothing holds is
                // one another program can take the place of before the process is created from it.
                #[cfg(feature = "testing")]
                kr_ipc::testing::created::note_words_here(
                    "backend",
                    &path.to_string_lossy(),
                    &arguments,
                );
                let child = start(&Spec {
                    program: &path,
                    arguments: &arguments,
                    directory: &directory,
                    environment: &environment,
                    session: Some(&session),
                    agent: &job,
                    stdin: Stdio::Overlapped,
                    stdout: Stdio::Overlapped,
                    stderr: Stdio::Overlapped,
                })?;
                // The caller stopped waiting while the process was being created: what was made
                // is ended here, with the file still held. The job's kill-on-close would end it too
                // when the closure's handle to the job closes; this makes the end independent of
                // which handle closes last, and the closure returns an error and not a process that
                // nobody receives.
                if cancelled.load(Ordering::Acquire) {
                    let _ = job.terminate(1);
                    return Err(std::io::Error::other("the start was given up"));
                }
                Ok((child, held))
            })
            .await
            .map_err(|error| format!("the server could not be started: {error}"))?
            .map_err(|error| {
                format!(
                    "{} could not be started: {error}",
                    spec.executable.display()
                )
            })?
        };
        let identity = match started_process_identity(child.id()) {
            Ok(identity) if identity.start_value.get() != START_VALUE_UNREAD => identity,
            Ok(_) => {
                let _ = job.terminate(1);
                return Err("the server ended as it started".to_owned());
            }
            Err(error) => {
                let _ = job.terminate(1);
                return Err(format!(
                    "the server started cannot be read, so it was ended: {error}"
                ));
            }
        };
        let errors = Arc::new(Tail::default());
        let output = child.overlapped_stdout.take();
        let input = child.overlapped_stdin.take();
        if let Some(mut stream) = child.overlapped_stderr.take() {
            let errors = Arc::clone(&errors);
            tokio::spawn(async move {
                let mut chunk = [0_u8; 4096];
                while let Ok(read) = stream.read(&mut chunk).await {
                    if read == 0 {
                        break;
                    }
                    errors.push(&chunk[..read]);
                }
            });
        }
        // The job is kept for whoever records the server, and is ended with it below.
        keep_agent(identity.clone(), Arc::clone(&job));
        // From here the guard holds it: whatever returns or is dropped below ends the job.
        let server = Self {
            identity,
            job,
            process: Arc::new(Mutex::new(child)),
            input: Input::new(input),
            output: Mutex::new(output),
            errors,
            retired: AtomicBool::new(false),
        };
        Ok((server, Unshown { held }))
    }

    /// Shows that the server was created from the file that was hashed.
    ///
    /// # Errors
    ///
    /// Returns why it was not shown to: the image could not be read, or is not the held file. The
    /// server is still running, and is the caller's to end.
    pub(crate) async fn show(&self, unshown: Unshown) -> Result<(), String> {
        let identity = self.identity.clone();
        // Off the runtime's threads: the process's image is opened and read by the system.
        tokio::task::spawn_blocking(move || show_image(&identity, &unshown.held))
            .await
            .map_err(|error| format!("the server's image could not be read: {error}"))?
            .map_err(|why| {
                format!("the server started does not run the code that was hashed: {why}")
            })
    }

    /// The process the kernel started, by its identifier and start.
    #[must_use]
    pub const fn identity(&self) -> &ProcessStartIdentity {
        &self.identity
    }

    /// The server's own job: the server and what its descendants created as their own children.
    #[must_use]
    pub fn job(&self) -> &Arc<AgentJob> {
        &self.job
    }

    /// Hands over the server's output and input, once.
    #[must_use]
    pub fn take_pipes(&self) -> Option<(Output, Input)> {
        let output = self
            .output
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()?;
        Some((output, self.input.clone()))
    }

    /// The last of what the server wrote to its error stream.
    #[must_use]
    pub fn error_tail(&self) -> String {
        self.errors.text()
    }

    /// Ends the server, and everything its job holds.
    ///
    /// `begun` is when the graceful stop of the server began: nothing is forced before
    /// [`super::GRACE_WINDOW`] after it. A session that is closing passes the moment its own stop
    /// began, so that its forcing of the processes it owns and this ending keep one clock.
    ///
    /// What comes back says how the server ended, which processes were ended by force, which are
    /// still running (the server too, when it would not end), and whether the job is empty.
    pub async fn retire(&self, owned: &dyn Owned, begun: tokio::time::Instant) -> Retirement {
        let mut retirement = end_tree(self, owned, begun).await;
        if retirement.ended == Ended::Alive && !retirement.survivors.contains(&self.identity) {
            retirement.survivors.push(self.identity.clone());
        }
        // The record settles the server as a root, whatever the ending found, and then, only for an
        // empty job, the registry lets the job go. A job that is not empty, or could not be read,
        // stays kept: its handle is the one that ends what is left in it when this worker ends,
        // and the conversations stay held until then.
        owned.retired(&self.identity, retirement.emptiness);
        if retirement.emptiness == Emptiness::Empty {
            release_agent(&self.identity);
        }
        // Whatever the ending found, the retirement is over: dropping the server afterwards is not
        // the drop of a start that was given up, and neither ends the job nor lets it go.
        self.retired.store(true, Ordering::Release);
        retirement
    }
}

impl Tree for Server {
    async fn root_running(&self) -> bool {
        still_running(&self.process)
    }

    async fn root_ended_within(&self, within: Duration) -> bool {
        // The moment is taken here, before the wait is handed to the blocking pool, which can
        // start it late: the wait is cut at the moment and not at a length of time from when it
        // starts.
        let deadline = std::time::Instant::now() + within;
        let process = Arc::clone(&self.process);
        // The wait is the system's own wait on the process, which returns the moment it ends; the
        // blocking pool takes it so that the runtime does not wait with it.
        tokio::task::spawn_blocking(move || ended_by(&process, deadline))
            .await
            .unwrap_or(false)
    }

    fn close_input(&self) {
        self.input.close();
    }

    async fn members(&self) -> Result<Vec<Member>, String> {
        let job = Arc::clone(&self.job);
        tokio::task::spawn_blocking(move || {
            // Every listed process is named, whatever reading it came to: one that ended after it
            // was listed (or whose number a stranger took) is `Gone`, not left out, because the
            // process it started in the meantime is in the job and not in the listing. Only a
            // listing of nothing is an empty job.
            Ok(job
                .process_ids()
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(|pid| named(job.member(pid)))
                .collect())
        })
        .await
        .map_err(|error| format!("the job could not be read: {error}"))?
    }

    async fn terminate(&self) -> Result<(), String> {
        let job = Arc::clone(&self.job);
        tokio::task::spawn_blocking(move || job.terminate(1))
            .await
            .map_err(|error| format!("the job could not be ended: {error}"))?
            .map_err(|error| error.to_string())
    }
}

/// Whether the server's own process still runs. A process that cannot be asked about is taken to
/// run: its input is closed, and its job is read and ended all the same. So is one that a wait is
/// holding the lock for, which has not ended or the wait would have returned: the check does not
/// wait for a wait that the ending has already given up on.
fn still_running(process: &Mutex<Child>) -> bool {
    let mut child = match process.try_lock() {
        Ok(child) => child,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return true,
    };
    !matches!(child.try_wait(), Ok(Some(_)))
}

/// Waits for the server's own process to end until `deadline`, and says whether it did. A moment
/// that has passed by the time the wait starts, or by the time the lock is held, is a wait of no
/// length: the lock is never held beyond the moment.
fn ended_by(process: &Mutex<Child>, deadline: std::time::Instant) -> bool {
    let mut child = process.lock().unwrap_or_else(PoisonError::into_inner);
    matches!(
        child.wait_for(deadline.saturating_duration_since(std::time::Instant::now())),
        Ok(Some(_))
    )
}

/// How the ending names one listed process after it was asked about: every one is named, and one
/// that was not held when asked about is `Gone`, never left out. A listing is a moment older than
/// the readings of its members, and a listing that dropped such a member would be empty beside the
/// process that member started in the meantime.
fn named(reading: MemberReading) -> Member {
    match reading {
        MemberReading::Held(identity) => Member::Held(identity),
        MemberReading::NotHeld => Member::Gone,
        MemberReading::Unreadable(why) => Member::Unreadable(why),
    }
}

impl Drop for Server {
    /// A server whose retirement never ran is a start that was given up or a server nobody ended:
    /// its input is closed, its job ended and let go. One whose retirement ran, with any result,
    /// left the job as the retirement decided: let go if empty, kept for what is in it if not.
    fn drop(&mut self) {
        if !self.retired.load(Ordering::Acquire) {
            // Closed for every holder of the pipe, so a server that ends with its input does.
            self.input.close();
            // The job holds the server and what it started, so nothing is left to find by hand.
            let _ = self.job.terminate(1);
            release_agent(&self.identity);
        }
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::identity::ProcessStartSource;

    use super::*;

    fn process(pid: u64) -> ProcessStartIdentity {
        ProcessStartIdentity::new(pid, ProcessStartSource::WindowsProcessCreationTime, 1)
    }

    /// Every listed process is named, whatever its reading came to: one that was not held when it
    /// was asked about is `Gone` and not left out, because a listing that dropped it would read as
    /// empty beside the process it started in the meantime.
    #[test]
    fn kr_req_07_60_a_listed_process_that_was_not_held_when_read_is_named_gone() {
        let held = process(8);
        assert_eq!(named(MemberReading::Held(held.clone())), Member::Held(held));
        assert_eq!(named(MemberReading::NotHeld), Member::Gone);
        assert_eq!(
            named(MemberReading::Unreadable("denied".to_owned())),
            Member::Unreadable("denied".to_owned())
        );
    }

    /// Ends the job a case made, whether the case passed or not.
    struct EndsWithCase(AgentJob);

    impl Drop for EndsWithCase {
        fn drop(&mut self) {
            let _ = self.0.terminate(1);
        }
    }

    /// A program that waits far longer than any case takes, started in `job`.
    fn waiting(job: &AgentJob) -> Child {
        let system = std::env::var_os("SystemRoot").expect("a system variable");
        let program = std::path::Path::new(&system)
            .join("System32")
            .join("ping.exe");
        let environment = Environment::from_pairs(&["PATH", "SystemRoot", "windir"].map(|name| {
            (
                std::ffi::OsString::from(name),
                std::env::var_os(name).expect("a system variable"),
            )
        }))
        .expect("an environment");
        let arguments = ["-n", "120", "127.0.0.1"].map(str::to_owned);
        start(&Spec {
            program: &program,
            arguments: &arguments,
            directory: std::path::Path::new(&system),
            environment: &environment,
            session: None,
            agent: job,
            stdin: Stdio::Null,
            stdout: Stdio::Null,
            stderr: Stdio::Null,
        })
        .expect("the program starts")
    }

    /// The wait for the server's process is cut at a moment, not at a length of time from when it
    /// starts: a moment that has passed is a wait of no length, and a process that ends before the
    /// moment is found ended.
    #[test]
    fn kr_req_07_53_a_wait_for_the_server_is_cut_at_a_moment_and_not_at_a_length() {
        let job = EndsWithCase(AgentJob::create().expect("a job"));
        let process = Mutex::new(waiting(&job.0));
        // The program runs for about two minutes, so the answer alone does not tell a wait of no
        // length from one of a few seconds: the time the call takes does.
        let moment = std::time::Instant::now();
        assert!(!ended_by(&process, moment));
        assert!(
            moment.elapsed() < Duration::from_secs(5),
            "a moment that had passed was waited for: the call took {:?}",
            moment.elapsed()
        );
        assert!(
            still_running(&process),
            "the wait that was not made ended nothing"
        );

        job.0.terminate(1).expect("the job ends");
        let far = std::time::Instant::now() + Duration::from_secs(60);
        assert!(
            ended_by(&process, far),
            "a process that ended is found ended"
        );
        assert!(!still_running(&process));
    }

    /// The check of whether the server's process runs does not wait for a wait that the ending
    /// gave up on and that still holds the process: the wait runs on the blocking pool after its
    /// future is dropped, and the check is the next thing the ending does.
    #[test]
    fn kr_req_07_53_the_check_of_the_server_does_not_wait_for_a_wait_in_progress() {
        let job = EndsWithCase(AgentJob::create().expect("a job"));
        let process = Arc::new(Mutex::new(waiting(&job.0)));
        let (held, is_held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = {
            let process = Arc::clone(&process);
            std::thread::spawn(move || {
                let _guard = process.lock().unwrap_or_else(PoisonError::into_inner);
                held.send(()).expect("the case is waiting");
                let _ = released.recv();
            })
        };
        is_held.recv().expect("the lock is held");
        // On a thread of its own, so that a check that waits fails the case and does not hang it.
        let (answer, answered) = std::sync::mpsc::channel();
        let checker = {
            let process = Arc::clone(&process);
            std::thread::spawn(move || {
                let _ = answer.send(still_running(&process));
            })
        };
        let answered = answered.recv_timeout(Duration::from_secs(60));
        release.send(()).expect("the holder is waiting");
        holder.join().expect("the holder ends");
        checker.join().expect("the check ends");
        assert_eq!(
            answered,
            Ok(true),
            "a process that a wait holds is taken to run, without waiting for the wait"
        );
    }
}
