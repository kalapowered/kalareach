//! Running a package's launch probe.
//!
//! A package can declare how to read the mode its application will run in: the application's own
//! diagnostic, the options of the launch that decide which configuration it reads, and where in
//! what it prints the mode is (see [`kr_plugin_sdk::launch_probe`]). This runs that declaration for
//! one launch, with what it can cost bounded: the probe is a program the package chose, run on this
//! host before a launch, so it gets no input, no shell, an environment its caller names, a short
//! deadline, a cap on what it may print, and a job of its own (a process group on Unix) that ends
//! with it, within the limits below.
//!
//! On Unix the group holds what the probe started. A descendant that makes a group or a session of
//! its own, or joins another group, is not in it, and the kill does not reach that descendant. The
//! probe itself is ended by its own number as well. On Windows the job holds what the probe started,
//! and closing it ends what an ending of it left. A probe that the system does not release within
//! [`CLEANUP_BOUND`] is waited for later by its thread, on both platforms, for as long as the
//! system takes: the thread keeps the process's handle, and what the caller asked it to keep, until
//! the process itself has ended. On Windows the thread waits for that one process, after the job
//! has been closed; what the job's other processes do is not waited for, and `left_in_job` reports
//! what the job held when the bound passed.
//!
//! One absolute deadline covers the whole operation, from the caller's first instant: creating the
//! process, reading its output, ending it and collecting it. The operation runs on one thread of its
//! own, which owns the process until it has ended it, so a process created after the deadline has
//! passed is ended at once by the thread that created it, and a caller that gave up at the deadline
//! has left nothing running that the thread does not end.
//!
//! Two calls run the operation. [`answer_within`] returns at the answer, or at the deadline as late,
//! and leaves the cleanup to the thread: what the caller asks it to keep, such as a permit or a
//! hold on the executable, is dropped by the thread after the process has been ended, and the
//! thread's end, with what the job still held, is noted in the cell the caller made beside the
//! deadline. [`run_within`] is the same call that also waits for the cleanup, to the deadline plus
//! [`CLEANUP_BOUND`] at the latest, and counts its time after that wait.
//!
//! The answer is a word or no word. A probe that cannot be started, does not finish, prints too
//! much or prints something the declaration cannot read records no mode and says why, and does not
//! stop a launch by itself: what the host could not read it does not guess at. One that did not
//! finish is marked late, so that a launch that must not run in a mode it could not read can tell
//! an application that did not finish from one whose answer holds no mode. A nonzero exit status
//! is not a failure: an application's diagnostic exits nonzero for a problem it reports in the
//! output the host reads, and the output is the answer.

use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use kr_plugin_sdk::launch_probe::LaunchProbe;

#[cfg(unix)]
use crate::inheriting::{START_LOCK_WAIT, inheriting_by};

/// How long a probe is given to print its answer and end, in all.
pub const DEADLINE: Duration = Duration::from_secs(5);

/// How long the thread that ran a probe is given, after the answer is known or the deadline has
/// passed, to end the probe's process and everything it started and to collect it. A placeholder
/// that the figures `Probed` reports will set.
pub const CLEANUP_BOUND: Duration = Duration::from_secs(1);

/// The most a probe may print, in bytes.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// How long the thread waits for output before it looks at the clock and at the cancel flag again.
const SLICE: Duration = Duration::from_millis(20);

/// The one clock a probe runs under, made by the caller before the call and before any queueing, so
/// that a call that waited for a thread has less time and not all of it.
#[derive(Clone, Debug)]
pub struct ProbeRun {
    /// The caller's first instant: what the call's whole time is measured from.
    pub begin: Instant,
    /// The deadline: the call gives its answer, or says it is late, no later than this.
    pub by: Instant,
    /// Set by the caller that gives up before the probe has ended. The thread sees it when it
    /// creates, reads and ends, and ends what it owns. Once it is set, no answer counts as in time.
    pub cancel: Arc<AtomicBool>,
    /// How the probe's own thread ended. The thread sets it when it ends, which for a late probe is
    /// after the call has returned. A call that starts no thread sets it itself, as for a thread
    /// that held no process, so that nobody who waits on it waits for a process that was never made.
    /// The caller owns the cell, made beside `cancel`, so it can read it whatever became of the
    /// call, including one it gave up on before the call returned.
    pub end: Arc<OnceLock<ThreadEnd>>,
}

impl ProbeRun {
    /// A run that begins now and has `deadline` to finish in.
    #[must_use]
    pub fn within(deadline: Duration) -> Self {
        let begin = Instant::now();
        Self {
            begin,
            by: begin + deadline,
            cancel: Arc::default(),
            end: Arc::default(),
        }
    }

    fn expired(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || Instant::now() >= self.by
    }

    /// Whether an answer that was complete at `at` is in time: `at` is before the deadline, and the
    /// caller has not given up.
    fn complete_in_time(&self, at: Instant) -> bool {
        at < self.by && !self.cancel.load(Ordering::SeqCst)
    }
}

/// What running a probe produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probed {
    /// The mode the application reported, exactly as it printed it, where the probe read one.
    pub mode: Option<String>,
    /// Why no mode was read, where none was.
    pub unread: Option<String>,
    /// Whether the probe's output had not ended when its deadline passed, or ended only after the
    /// caller gave up: the application did not finish in time, as against one that finished with
    /// something no mode can be read from. It holds also for an application that printed a mode
    /// and then went on running, whose output the host does not use.
    pub late: bool,
    /// From the run's first instant to the return of the call, a wait for a thread included, and
    /// for [`run_within`] the wait for the cleanup.
    pub took: Duration,
    /// How the probe's own thread ended: the run's `end` cell. It is set when that thread ends,
    /// which for a late probe, and for an answer that [`answer_within`] returned, is after the call
    /// has returned, and for a process that was not collected within the cleanup bound is after the
    /// thread has collected it.
    pub thread: Arc<OnceLock<ThreadEnd>>,
}

/// How the probe's own thread ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadEnd {
    /// From the run's first instant to the end of the thread, its cleanup included.
    pub took: Duration,
    /// Whether the probe's process was ended and collected within the cleanup bound. It is also true
    /// when the thread holds no process: none was created, or a start that created one gave up on
    /// ending it within the bound.
    pub collected_in_bound: bool,
    /// What the probe's job still held when the bound passed.
    pub left_in_job: LeftInJob,
}

/// What a probe's job still held when the bound passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftInJob {
    /// No job was read: this platform keeps none for a probe, or no process was made to be in one.
    NoJob,
    /// The processes the job held when the bound passed, which is none for a job whose processes
    /// were all ended. It counts the processes the job holds now and not those it has held.
    Count(u32),
    /// The job would not say what it held, so the cleanup is not known to have ended everything.
    Unreadable,
}

/// How the cleanup of a probe's process ended.
#[derive(Clone, Copy, Debug)]
struct Ended {
    collected_in_bound: bool,
    left_in_job: LeftInJob,
}

impl Ended {
    /// A cleanup that leaves no job to read: Unix keeps none, whatever became of the process.
    #[cfg(unix)]
    const fn without_a_job(collected_in_bound: bool) -> Self {
        Self {
            collected_in_bound,
            left_in_job: LeftInJob::NoJob,
        }
    }

    /// What a thread that holds no process reports.
    const NO_PROCESS: Self = Self {
        collected_in_bound: true,
        left_in_job: LeftInJob::NoJob,
    };
}

impl Probed {
    fn read(mode: String) -> Self {
        Self {
            mode: Some(mode),
            unread: None,
            late: false,
            took: Duration::ZERO,
            thread: Arc::default(),
        }
    }

    fn unread(why: impl Into<String>) -> Self {
        Self {
            mode: None,
            unread: Some(why.into()),
            late: false,
            took: Duration::ZERO,
            thread: Arc::default(),
        }
    }

    fn late(why: impl Into<String>) -> Self {
        Self {
            late: true,
            ..Self::unread(why)
        }
    }
}

/// What the probe's thread knew when it stopped reading.
enum Answer {
    Printed {
        /// What the process printed.
        bytes: Vec<u8>,
        /// When its output ended.
        complete: Instant,
    },
    TooMuch,
    Unread(String),
    Late,
}

/// What the probe's thread tells the call, in this order.
enum Message {
    /// The answer is known. The thread now ends the process.
    Answered(Answer),
    /// The process is ended and collected, or the bound for that has passed.
    Cleaned,
}

/// What the probe's thread is given.
struct Work {
    executable: PathBuf,
    arguments: Vec<String>,
    directory: PathBuf,
    environment: Vec<(OsString, OsString)>,
    run: ProbeRun,
    cap: usize,
    /// What the caller asked the thread to keep until the process has been ended.
    keep: Box<dyn Send>,
}

/// How a call stands when it has started the probe's thread and waited for its answer.
enum Reached {
    /// The call is over: it started no thread, or the thread did not answer by the deadline, or
    /// its answer was lost.
    Over(Probed),
    /// The thread's answer, and the end of the channel the thread tells the rest on.
    Answered {
        answer: Answer,
        rest: mpsc::Receiver<Message>,
    },
}

/// Runs `probe` against `executable` for a launch whose own arguments are `launch`, in
/// `directory`, and reads the mode from what it prints, within the deadline `run` holds and with
/// `cap` bytes of output. A launch and the doctor give a run of [`DEADLINE`] and
/// [`MAX_OUTPUT_BYTES`]; this host's own tests give a longer deadline, so that they decide by what
/// a program prints and not by how soon a machine starts it, or a smaller cap.
///
/// The probe runs in `environment` and in no other: the whole set of variables, which the caller
/// gives and nothing of this process's own is added to. A caller that probes for a launch gives the
/// environment that launch runs in, and the doctor gives its own process's variables. It runs in the
/// launch's own directory, and belongs on a thread that may block.
///
/// The call returns by `run.by` plus [`CLEANUP_BOUND`] at the latest: it waits for the thread to
/// end the process. Where the probe is not done at `run.by` the call returns it as late and the
/// probe's thread, which owns the process, goes on to end it.
#[must_use]
pub fn run_within(
    executable: &Path,
    probe: &LaunchProbe,
    launch: &[String],
    directory: &Path,
    environment: &[(OsString, OsString)],
    run: &ProbeRun,
    cap: usize,
) -> Probed {
    match reach(
        executable,
        probe,
        launch,
        directory,
        environment,
        run,
        cap,
        Box::new(()),
    ) {
        Reached::Over(probed) => probed,
        Reached::Answered { answer, rest } => {
            // The process is ended before the call returns, for as long as the bound allows.
            let ended_by = run.by + CLEANUP_BOUND;
            let _ = rest.recv_timeout(ended_by.saturating_duration_since(Instant::now()));
            conclude(read_answer(answer, executable, probe, run, cap), run)
        }
    }
}

/// Runs `probe` as [`run_within`] does, and returns at the answer: it does not wait for the thread
/// to end the process.
///
/// The answer is the thread's, or `run.by` for a probe that has not answered by then, which is late
/// and has the thread told to give up. The thread goes on to end the process and everything it
/// started, within [`CLEANUP_BOUND`] where the system lets the process end, and goes on waiting for
/// the process where it does not. It drops `keep` only after that, so that what the caller asks to
/// be kept until then, such as a permit or a hold on the executable, is not let go while a process
/// of the probe may still be made or run. Its end, with what the job still held when the bound
/// passed, is set in `run.end`: a caller that needs the cleanup read waits on that cell, and one that
/// made the cell reads it whatever became of the call.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn answer_within(
    executable: &Path,
    probe: &LaunchProbe,
    launch: &[String],
    directory: &Path,
    environment: &[(OsString, OsString)],
    run: &ProbeRun,
    cap: usize,
    keep: impl Send + 'static,
) -> Probed {
    match reach(
        executable,
        probe,
        launch,
        directory,
        environment,
        run,
        cap,
        Box::new(keep),
    ) {
        Reached::Over(probed) => probed,
        Reached::Answered { answer, .. } => {
            conclude(read_answer(answer, executable, probe, run, cap), run)
        }
    }
}

/// What a call has said about itself once it ends: its time, taken now, and the cell its thread
/// ends in.
fn conclude(probed: Probed, run: &ProbeRun) -> Probed {
    Probed {
        took: run.begin.elapsed(),
        thread: Arc::clone(&run.end),
        ..probed
    }
}

/// The answer of a probe that did not finish by the deadline.
fn late(executable: &Path, run: &ProbeRun) -> Probed {
    Probed::late(format!(
        "{} did not finish within {} ms",
        executable.display(),
        run.by.saturating_duration_since(run.begin).as_millis()
    ))
}

/// Notes that a call which started no thread ended as a thread that holds no process does.
fn ended_without_a_process(run: &ProbeRun) {
    let _ = run.end.set(ThreadEnd {
        took: run.begin.elapsed(),
        collected_in_bound: Ended::NO_PROCESS.collected_in_bound,
        left_in_job: Ended::NO_PROCESS.left_in_job,
    });
}

/// Starts the probe's thread and waits for its answer until the deadline: the part of both calls
/// that comes before they differ in what they wait for after it.
#[allow(clippy::too_many_arguments)]
fn reach(
    executable: &Path,
    probe: &LaunchProbe,
    launch: &[String],
    directory: &Path,
    environment: &[(OsString, OsString)],
    run: &ProbeRun,
    cap: usize,
    keep: Box<dyn Send>,
) -> Reached {
    let arguments = match probe.invocation(launch) {
        Ok(arguments) => arguments,
        Err(why) => {
            // What the caller asked to keep is let go before the end is noted, as the thread does.
            drop(keep);
            ended_without_a_process(run);
            return Reached::Over(conclude(Probed::unread(why), run));
        }
    };
    // A call that waited for a thread until its deadline has passed starts nothing.
    if run.expired() {
        drop(keep);
        ended_without_a_process(run);
        return Reached::Over(conclude(late(executable, run), run));
    }
    let (sender, receiver) = mpsc::channel();
    let work = Work {
        executable: executable.to_path_buf(),
        arguments,
        directory: directory.to_path_buf(),
        environment: environment.to_vec(),
        run: run.clone(),
        cap,
        keep,
    };
    #[cfg(feature = "testing")]
    seams::thread_started(directory);
    if let Err(error) = begin_thread(work, sender) {
        ended_without_a_process(run);
        return Reached::Over(conclude(
            Probed::unread(format!(
                "a thread to run {} could not be started: {error}",
                executable.display()
            )),
            run,
        ));
    }
    let waited = run.by.saturating_duration_since(Instant::now());
    #[cfg(feature = "testing")]
    seams::pause_at(seams::Point::Receive, directory);
    match receiver.recv_timeout(waited) {
        Ok(Message::Answered(answer)) => Reached::Answered {
            answer,
            rest: receiver,
        },
        Ok(Message::Cleaned) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            Reached::Over(conclude(
                Probed::unread(format!(
                    "what {} printed was lost when its reader ended",
                    executable.display()
                )),
                run,
            ))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // The thread owns the process, and ends it when it sees this or when its create returns.
            run.cancel.store(true, Ordering::SeqCst);
            Reached::Over(conclude(late(executable, run), run))
        }
    }
}

/// Starts the probe's own thread, which owns `work`. A system that refuses the thread says so, and
/// what `work` holds is dropped.
fn begin_thread(work: Work, answers: mpsc::Sender<Message>) -> std::io::Result<()> {
    #[cfg(feature = "testing")]
    if seams::thread_refused(&work.directory) {
        return Err(std::io::Error::other("refused by a case"));
    }
    std::thread::Builder::new()
        .name("launch-probe".to_owned())
        .spawn(move || operate(work, &answers))
        .map(|_| ())
}

/// What the answer of the thread is, as the call reports it.
fn read_answer(
    answer: Answer,
    executable: &Path,
    probe: &LaunchProbe,
    run: &ProbeRun,
    cap: usize,
) -> Probed {
    let shown = executable.display();
    match answer {
        // However soon the call has it, an answer that was complete after the deadline is late.
        Answer::Printed { complete, .. } if !run.complete_in_time(complete) => {
            late(executable, run)
        }
        Answer::Printed { bytes, .. } => probe.read_mode(&bytes).map_or_else(
            || {
                Probed::unread(format!(
                    "what {shown} printed holds no mode at {}",
                    probe.mode
                ))
            },
            Probed::read,
        ),
        Answer::TooMuch => Probed::unread(format!("{shown} printed more than {cap} bytes")),
        Answer::Unread(why) => Probed::unread(why),
        Answer::Late => late(executable, run),
    }
}

/// The probe's own thread: creates the process, reads what it prints until the deadline, tells the
/// call, ends the process and collects it, drops what the caller asked it to keep, and notes how it
/// ended.
fn operate(work: Work, answers: &mpsc::Sender<Message>) {
    #[cfg(feature = "testing")]
    seams::pause_at(seams::Point::Create, &work.directory);
    let (answer, mut process) = match Process::start(
        &work.executable,
        &work.arguments,
        &work.directory,
        &work.environment,
        work.run.by,
    ) {
        Err(error) => (
            Answer::Unread(format!(
                "{} could not be started to read its mode: {error}",
                work.executable.display()
            )),
            None,
        ),
        Ok(mut process) => {
            // Created after the deadline, or after the caller gave up: nothing is read, and this
            // thread, which made it, ends it below.
            let answer = if work.run.expired() {
                Answer::Late
            } else {
                read_output(&mut process, &work)
            };
            (answer, Some(process))
        }
    };
    let _ = answers.send(Message::Answered(answer));
    #[cfg(feature = "testing")]
    seams::pause_at(seams::Point::Cleanup, &work.directory);
    let ended = process.as_mut().map_or(Ended::NO_PROCESS, |process| {
        process.end(Instant::now() + CLEANUP_BOUND)
    });
    let _ = answers.send(Message::Cleaned);
    // A process the system has not let go of within the bound is waited for by the thread that owns
    // it, for as long as the system takes, so that none stays running or uncollected for the rest of
    // this process's life, and what the caller asked to be kept is not let go while it still runs.
    match process {
        Some(process) if !ended.collected_in_bound => process.collect(),
        other => drop(other),
    }
    // What the caller asked to be kept is let go once the process has ended, and before the end is
    // noted, so that whoever reads the end finds it let go.
    drop(work.keep);
    let _ = work.run.end.set(ThreadEnd {
        took: work.run.begin.elapsed(),
        collected_in_bound: ended.collected_in_bound,
        left_in_job: ended.left_in_job,
    });
}

/// What the output of a process offers at a moment.
enum Readable {
    /// Data to read, or the end of the file, which a read says.
    Ready,
    /// Neither yet.
    NotYet,
}

/// Reads what the process prints, until its end of the file, the cap, a failure or the deadline.
fn read_output(process: &mut Process, work: &Work) -> Answer {
    let shown = work.executable.display();
    let mut printed = Vec::new();
    let mut chunk = [0_u8; 8192];
    // None is the end of the file; anything else is what stopped the reading before it.
    let stopped = loop {
        if work.run.expired() {
            return Answer::Late;
        }
        let wait = work
            .run
            .by
            .saturating_duration_since(Instant::now())
            .min(SLICE);
        match process.readable(wait) {
            Ok(Readable::NotYet) => continue,
            Ok(Readable::Ready) => {}
            Err(error) => {
                break Some(Answer::Unread(format!(
                    "what {shown} printed could not be read: {error}"
                )));
            }
        }
        // One byte past the cap is read, and says that the cap was passed.
        let room = (work.cap + 1 - printed.len()).min(chunk.len());
        match process.read(&mut chunk[..room]) {
            Ok(0) => break None,
            Ok(read) => {
                printed.extend_from_slice(&chunk[..read]);
                if printed.len() > work.cap {
                    break Some(Answer::TooMuch);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                break Some(Answer::Unread(format!(
                    "what {shown} printed could not be read: {error}"
                )));
            }
        }
    };
    #[cfg(feature = "testing")]
    seams::pause_at(seams::Point::FinalRead, &work.directory);
    // The loop has ended. Whatever ended it, an answer read after the deadline, or once the caller
    // has given up, is late.
    let complete = Instant::now();
    if !work.run.complete_in_time(complete) {
        return Answer::Late;
    }
    stopped.unwrap_or(Answer::Printed {
        bytes: printed,
        complete,
    })
}

/// The seam the cases of the probe's deadline stand in; it does not exist in a shipped build.
#[cfg(feature = "testing")]
pub mod seams {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};
    use std::time::Duration;

    /// A point of the probe's call or thread at which a case holds it back.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Point {
        /// Before the thread creates its process.
        Create,
        /// After the thread's final read of the output and before it notes when the answer was
        /// complete.
        FinalRead,
        /// In the call, after it has worked out how long to wait for the thread's answer and
        /// before it waits.
        Receive,
        /// After the thread has told the call its answer and before it ends the process.
        Cleanup,
        /// After the cleanup bound has passed with the process not collected, before the thread
        /// waits for it.
        Collect,
    }

    static DELAYS: Mutex<Vec<(Point, PathBuf, Duration)>> = Mutex::new(Vec::new());

    static COLLECTION_HOLD: Mutex<Vec<(PathBuf, Duration)>> = Mutex::new(Vec::new());

    static STARTED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    static REACHED: Mutex<Vec<(Point, PathBuf)>> = Mutex::new(Vec::new());

    /// The directories whose probe is refused a thread.
    static THREAD_REFUSED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// The directories whose probe's job is refused its ending.
    #[cfg(windows)]
    static JOB_LEFT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// The directories whose probe's job refuses to say what it holds.
    #[cfg(windows)]
    static JOB_UNREAD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    fn set_member(list: &Mutex<Vec<PathBuf>>, directory: &Path, member: bool) {
        let mut list = list.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|here| here != directory);
        if member {
            list.push(directory.to_path_buf());
        }
    }

    fn is_member(list: &Mutex<Vec<PathBuf>>, directory: &Path) -> bool {
        list.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|here| here == directory)
    }

    /// Makes a probe that is to run in `directory` find that the system refuses it a thread, as one
    /// that is out of them would, or stops doing so.
    pub fn refuse_thread(directory: &Path, refuse: bool) {
        set_member(&THREAD_REFUSED, directory, refuse);
    }

    pub(super) fn thread_refused(directory: &Path) -> bool {
        is_member(&THREAD_REFUSED, directory)
    }

    /// Makes the job of a probe that is to run in `directory` refuse to be ended, so that it keeps
    /// the probe's process, or stops doing so. The job's closing still ends what it holds.
    #[cfg(windows)]
    pub fn leave_in_job(directory: &Path, leave: bool) {
        set_member(&JOB_LEFT, directory, leave);
    }

    #[cfg(windows)]
    pub(super) fn job_left(directory: &Path) -> bool {
        is_member(&JOB_LEFT, directory)
    }

    /// Makes the job of a probe that is to run in `directory` refuse to say what it holds, or stops
    /// doing so.
    #[cfg(windows)]
    pub fn unread_in_job(directory: &Path, unread: bool) {
        set_member(&JOB_UNREAD, directory, unread);
    }

    #[cfg(windows)]
    pub(super) fn job_unread(directory: &Path) -> bool {
        is_member(&JOB_UNREAD, directory)
    }

    /// Whether a probe that runs in `directory` has come to `point`, whether or not a delay holds it
    /// there.
    pub fn point_reached(point: Point, directory: &Path) -> bool {
        REACHED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|(at, here)| *at == point && here == directory)
    }

    /// How many threads the probe has started for `directory`.
    pub fn threads_started(directory: &Path) -> usize {
        STARTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|here| *here == directory)
            .count()
    }

    pub(super) fn thread_started(directory: &Path) {
        STARTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(directory.to_path_buf());
    }

    /// Makes a probe that is to run in `directory` wait this long at `point`, or stops doing so.
    pub fn delay_at(point: Point, directory: &Path, delay: Option<Duration>) {
        let mut delays = DELAYS.lock().unwrap_or_else(PoisonError::into_inner);
        delays.retain(|(held, here, _)| !(*held == point && here == directory));
        if let Some(delay) = delay {
            delays.push((point, directory.to_path_buf(), delay));
        }
    }

    /// Makes the collection of a probe that is to run in `directory` wait this long, as one the
    /// kernel does not let go of would, or stops doing so. On Unix the wait counts from the
    /// process's creation; on Windows it counts from the call that ends the process, that is, from
    /// the answer, so that it holds for the whole bound after the answer whenever the answer comes.
    /// On both it holds the thread's wait for the process after the bound, until the hold is over.
    /// Each directory is held on its own.
    pub fn hold_collection(directory: &Path, hold: Option<Duration>) {
        let mut holds = COLLECTION_HOLD
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        holds.retain(|(here, _)| here != directory);
        if let Some(hold) = hold {
            holds.push((directory.to_path_buf(), hold));
        }
    }

    #[cfg(unix)]
    pub(super) fn collection_held_until(directory: &Path) -> Option<std::time::Instant> {
        COLLECTION_HOLD
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(here, _)| here == directory)
            .map(|(_, hold)| std::time::Instant::now() + *hold)
    }

    #[cfg(windows)]
    pub(super) fn collection_hold(directory: &Path) -> Option<Duration> {
        COLLECTION_HOLD
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(here, _)| here == directory)
            .map(|(_, hold)| *hold)
    }

    pub(super) fn pause_at(point: Point, directory: &Path) {
        REACHED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((point, directory.to_path_buf()));
        let delay = DELAYS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(held, here, _)| *held == point && here == directory)
            .map(|(.., delay)| *delay);
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
    }
}

/// The process a probe is, and what ends it and everything it started.
#[cfg(unix)]
struct Process {
    child: std::process::Child,
    output: std::process::ChildStdout,
    /// The directory the probe runs in, which names it to the cases' seams.
    #[cfg(feature = "testing")]
    directory: PathBuf,
    /// Until when a case holds the child's collection back.
    #[cfg(feature = "testing")]
    held_until: Option<Instant>,
}

#[cfg(unix)]
impl Process {
    fn start(
        executable: &Path,
        arguments: &[String],
        directory: &Path,
        environment: &[(OsString, OsString)],
        by: Instant,
    ) -> std::io::Result<Self> {
        use std::os::unix::process::CommandExt as _;

        let mut command = std::process::Command::new(executable);
        command
            .args(arguments)
            .current_dir(directory)
            .env_clear()
            .envs(environment.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            // A group of its own, so ending the probe ends what it started.
            .process_group(0);
        #[cfg(feature = "testing")]
        kr_ipc::testing::created::note_here("backend-probe", &command);
        // The start lock is held for the call that creates the process and no longer. A start
        // that cannot take it by the probe's deadline, or within the lock's own wait, is not made.
        let mut child = {
            let _guard = inheriting_by(by.min(Instant::now() + START_LOCK_WAIT)).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no start could be made before the deadline",
                )
            })?;
            command.spawn()?
        };
        let output = child.stdout.take().expect("the output is piped");
        Ok(Self {
            child,
            output,
            #[cfg(feature = "testing")]
            directory: directory.to_path_buf(),
            #[cfg(feature = "testing")]
            held_until: seams::collection_held_until(directory),
        })
    }

    /// Waits up to `wait` for the output to have data or to end.
    fn readable(&self, wait: Duration) -> std::io::Result<Readable> {
        use std::os::fd::AsFd as _;

        let output = self.output.as_fd();
        let mut fds = [rustix::event::PollFd::new(
            &output,
            rustix::event::PollFlags::IN,
        )];
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(wait.subsec_nanos()),
        };
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => Ok(Readable::NotYet),
            // Data, or the end of the file or a hang-up: a read says which.
            Ok(_) => Ok(Readable::Ready),
            Err(errno) => Err(errno.into()),
        }
    }

    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.output.read(buffer)
    }

    /// Ends the probe's group and the probe by its own number, waits for the probe until `until`,
    /// and says whether the probe was collected. Unix keeps no job for a probe.
    fn end(&mut self, until: Instant) -> Ended {
        if let Some(group) = i32::try_from(self.child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            // Best effort: a group that has ended already cannot be signalled, which is the
            // outcome wanted.
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        // A probe that left its group is ended by its process number as well.
        let _ = self.child.kill();
        while !self.collected() {
            if Instant::now() >= until {
                return Ended::without_a_job(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ended::without_a_job(true)
    }

    /// Whether the probe has been collected, or cannot be asked about.
    fn collected(&mut self) -> bool {
        #[cfg(feature = "testing")]
        if self.held_until.is_some_and(|held| Instant::now() < held) {
            return false;
        }
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// Waits, for as long as the kernel takes, for the probe, which has been ended, so that it is
    /// not left uncollected, and then lets go of it.
    fn collect(self) {
        #[cfg(feature = "testing")]
        seams::pause_at(seams::Point::Collect, &self.directory);
        #[cfg(feature = "testing")]
        if let Some(held) = self.held_until {
            std::thread::sleep(held.saturating_duration_since(Instant::now()));
        }
        let mut child = self.child;
        let _ = child.wait();
    }
}

/// The process a probe is, and what ends it and everything it started.
#[cfg(windows)]
struct Process {
    child: crate::windows::launch::Child,
    output: std::fs::File,
    /// The job the probe runs in: kill-on-close, so nothing it started outlives it.
    job: crate::windows::job::AgentJob,
    /// The directory the probe runs in, which names it to the cases' seams.
    #[cfg(feature = "testing")]
    directory: PathBuf,
    /// How long a case holds the probe's collection back, counted from the call that ends it.
    #[cfg(feature = "testing")]
    held_for: Option<Duration>,
    /// Until when a case holds it back: set by the call that ends the probe.
    #[cfg(feature = "testing")]
    held_until: Option<Instant>,
}

#[cfg(windows)]
impl Process {
    fn start(
        executable: &Path,
        arguments: &[String],
        directory: &Path,
        environment: &[(OsString, OsString)],
        _by: Instant,
    ) -> std::io::Result<Self> {
        let environment = crate::windows::launch::Environment::from_pairs(environment)
            .map_err(std::io::Error::other)?;
        let job = crate::windows::job::AgentJob::create_owning()?;
        #[cfg(feature = "testing")]
        kr_ipc::testing::created::note_words_here(
            "backend-probe",
            &executable.to_string_lossy(),
            arguments,
        );
        // A process that was created and cannot be started is given the cleanup bound to end in.
        let mut child = crate::windows::launch::start_within(
            &crate::windows::launch::Spec {
                program: executable,
                arguments,
                directory,
                environment: &environment,
                session: None,
                agent: &job,
                stdin: crate::windows::launch::Stdio::Null,
                stdout: crate::windows::launch::Stdio::Blocking,
                stderr: crate::windows::launch::Stdio::Null,
            },
            CLEANUP_BOUND,
        )?;
        let output = child.stdout.take().expect("the output is piped");
        // Set once the process is made, so that they touch the probe's ending and not its start.
        #[cfg(feature = "testing")]
        {
            if seams::job_left(directory) {
                job.refuse_to_end(true);
            }
            if seams::job_unread(directory) {
                job.refuse_to_list(true);
            }
        }
        Ok(Self {
            child,
            output,
            job,
            #[cfg(feature = "testing")]
            directory: directory.to_path_buf(),
            #[cfg(feature = "testing")]
            held_for: seams::collection_hold(directory),
            #[cfg(feature = "testing")]
            held_until: None,
        })
    }

    /// Waits up to `wait` for the output to have data or to end.
    fn readable(&self, wait: Duration) -> std::io::Result<Readable> {
        match crate::windows::launch::available(&self.output)? {
            // Broken: the end of the file, which a read says.
            None => Ok(Readable::Ready),
            Some(0) => {
                std::thread::sleep(wait.min(Duration::from_millis(5)));
                Ok(Readable::NotYet)
            }
            Some(_) => Ok(Readable::Ready),
        }
    }

    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.output.read(buffer)
    }

    /// Ends the probe's job, waits for the probe until `until`, says whether the probe ended, and
    /// reads what the job still holds, within the same time.
    fn end(&mut self, until: Instant) -> Ended {
        let _ = self.job.terminate(1);
        #[cfg(feature = "testing")]
        if let Some(held_for) = self.held_for {
            // A kernel that does not let go of the process, from this call: the wait is over at the
            // bound, or when the hold is.
            let held_until = Instant::now() + held_for;
            self.held_until = Some(held_until);
            std::thread::sleep(
                held_until
                    .min(until)
                    .saturating_duration_since(Instant::now()),
            );
            if held_until > until {
                return Ended {
                    collected_in_bound: false,
                    left_in_job: self.left_in_job(until),
                };
            }
        }
        let collected_in_bound = matches!(
            self.child
                .wait_for(until.saturating_duration_since(Instant::now())),
            Ok(Some(_))
        );
        Ended {
            collected_in_bound,
            left_in_job: self.left_in_job(until),
        }
    }

    /// Waits, for as long as the system takes, for the probe's process, which the job's ending was
    /// asked to end or was refused, and then lets go of it. The job is closed first: its closing ends
    /// what its ending left, a refused ending included, and the process handle is kept until the
    /// process has ended, so that what the caller asked to be kept is not let go while the process
    /// still holds its executable.
    fn collect(self) {
        #[cfg(feature = "testing")]
        seams::pause_at(seams::Point::Collect, &self.directory);
        #[cfg(feature = "testing")]
        if let Some(held) = self.held_until {
            std::thread::sleep(held.saturating_duration_since(Instant::now()));
        }
        let Self { mut child, job, .. } = self;
        drop(job);
        let _ = child.wait();
    }

    /// What the job holds now, read until it holds nothing or `until` has passed, once at least. The
    /// probe's process ending does not empty the job: what it started is ended by the job's ending,
    /// which takes a moment. The count is of the processes the job holds, not of those it has held.
    fn left_in_job(&self, until: Instant) -> LeftInJob {
        loop {
            match self.job.process_ids() {
                Err(_) => return LeftInJob::Unreadable,
                Ok(held) if held.is_empty() => return LeftInJob::Count(0),
                Ok(held) if Instant::now() >= until => {
                    return LeftInJob::Count(u32::try_from(held.len()).unwrap_or(u32::MAX));
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}
