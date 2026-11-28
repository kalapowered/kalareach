//! The job object a session's processes are held by.
//!
//! Section 7: *the worker holds the sole owning handle for a per-session Job Object with
//! kill-on-close. Owned child processes join it before execution. Default breakaway is disabled.*
//! Each of those three is a decision this module makes and a test can check.
//!
//! **Sole owning handle.** The job is created without a name, so nothing else on the machine can
//! open it by asking for it; the only handle is this one. Kill-on-close then means what it says: a
//! worker that crashes, is killed, or exits without closing its session still takes the processes
//! down with it, because the last handle to the job goes with the process that held it.
//!
//! **Joined before execution.** A process that ran before it was assigned could have started
//! children of its own that are outside the job for ever. So the operating system puts the shell
//! into the job as part of creating it, through the create's own job-list attribute: there is no
//! window in which it is running and unheld, and none in which it exists and is unheld either, so
//! a worker that dies between the create and the first instruction still takes it down. The shell
//! is created suspended on top of that, and the kernel is asked whether it really holds it before
//! anything runs.
//!
//! **Breakaway disabled.** Neither `JOB_OBJECT_LIMIT_BREAKAWAY_OK` nor
//! `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK` is set, so a child that asks to be created outside the
//! job is refused rather than granted. This is not the same question as nesting: a vendor sandbox
//! that creates a job of its own nests inside this one, which Windows 8 and later support, and
//! that child job's limits apply on top of these rather than instead of them. \[S48\]
//!
//! **What is deliberately outside it.** A program the person asks the worker to start so that it
//! outlives the session is created outside this job, and the closure lists it as an external
//! resource while it runs. Existing browsers, simulators and their shared services are never in the
//! job and are never ended by closing it.
//!
//! **What this worker is not in.** The worker process itself is never assigned to the job it owns.
//! Kill-on-close would then make the worker's own exit its own killer, and section 7 is explicit
//! that a Windows worker does not belong to a kill-on-close job that something else owns either.
//!
//! **An agent's job.** An agent the session's broker launches runs in a job of its own, for a
//! different reason: so that the broker can say which processes are that agent's. The parent a
//! Windows process names is kept after that parent exits, so a chain of parents read back from the
//! kernel proves nothing here; a job does. The agent joins its job before it runs and breakaway is
//! disabled, so the job holds the agent and every process the agent starts, and nothing else. It
//! is not kill-on-close: it is a record of who belongs to the agent, not a second owner of the
//! agent's lifetime, which stays what it is without one. The exception is the job of an
//! application server the worker starts itself ([`AgentJob::create_owning`]): that job is
//! kill-on-close, because the worker is the server's only owner and the job is what ends the server
//! and everything it started.

#![expect(
    unsafe_code,
    reason = "creating a job object and moving a process into it have no safe form"
)]

use std::collections::BTreeMap;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use kr_protocol::identity::ProcessStartIdentity;
use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, FILETIME, HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
    PROCESS_TERMINATE,
};

/// How many process identifiers one query asks the job for before it asks again with more room.
const FIRST_QUERY_CAPACITY: usize = 64;

/// The most a query will ever ask for, so a job with a runaway number of processes cannot make
/// this allocate without bound.
const MAX_QUERY_CAPACITY: usize = 16 * 1024;

/// What asking a job about one process identifier came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberReading {
    /// The process holding the identifier is in the job, and this is its identity: its creation
    /// time was read through the same open handle the job was asked about.
    Held(ProcessStartIdentity),
    /// No process holds the identifier, or the one that does is not in the job. An identifier
    /// listed by a job and held by a process outside it is a stranger that took the number.
    NotHeld,
    /// The process could not be asked about, for the reason given.
    Unreadable(String),
}

/// A job object this worker owns, holding one session's processes.
#[derive(Debug)]
pub struct SessionJob {
    job: Job,
}

impl SessionJob {
    /// Creates the session's job: unnamed, kill-on-close, breakaway disabled.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job cannot be created or its limits cannot
    /// be set. A caller that cannot have a job has a named launch failure to report; it never
    /// carries on as though it had one.
    pub fn create() -> std::io::Result<Self> {
        let job = Job::create(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        // Read back from the operating system before this job is anybody's boundary. A job whose
        // limits are not what section 7 requires is a named launch failure here rather than a
        // session that carries on owning less than it says it does.
        if !job.kills_on_close()? {
            return Err(std::io::Error::other(
                "the session's job object does not end what it holds when it is closed",
            ));
        }
        if job.breakaway_permitted()? {
            return Err(std::io::Error::other(
                "the session's job object would let a child break away from it",
            ));
        }
        Ok(Self { job })
    }

    /// Returns the handle a process creation names this job by.
    ///
    /// The creation's job-list attribute takes the job's own handle, which is how the operating
    /// system performs the assignment itself rather than leaving it to a second call.
    pub(super) fn handle(&self) -> HANDLE {
        self.job.raw()
    }

    /// Returns whether a process is inside this job.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when it will not say.
    pub fn holds(&self, process: &OwnedHandle) -> std::io::Result<bool> {
        self.job.holds(process.as_raw_handle().cast())
    }

    /// Reads the process holding `pid` as a member of this job, or says it is not one.
    ///
    /// The job is asked about the process through a handle, and the process's creation time is read
    /// through that same handle, so the identity returned is the identity of a process the job
    /// holds and not of whatever holds the number a moment later.
    #[must_use]
    pub fn member(&self, pid: u32) -> MemberReading {
        self.job.member(pid)
    }

    /// Returns whether this job still permits a child to break away from it.
    ///
    /// Read back from the operating system rather than from what was asked for, because what the
    /// ownership record claims has to be what the kernel is enforcing.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the limits cannot be read.
    pub fn breakaway_permitted(&self) -> std::io::Result<bool> {
        self.job.breakaway_permitted()
    }

    /// Returns whether closing the last handle to this job ends the processes it holds.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the limits cannot be read.
    pub fn kills_on_close(&self) -> std::io::Result<bool> {
        self.job.kills_on_close()
    }

    /// Returns the user-interface restrictions the job sets, as the kernel reads them back.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when they cannot be read.
    #[cfg(feature = "testing")]
    pub fn ui_restrictions(&self) -> std::io::Result<u32> {
        self.job.ui_restrictions()
    }

    /// Returns the identifiers of every process the job currently holds.
    ///
    /// This is the process tree. A descendant that changed its session, detached, or was started
    /// by something the shell started is in it just the same, which is what makes this a boundary
    /// rather than a guess. An identifier alone is not an identity: the caller asks the operating
    /// system to describe each one before it records it.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job will not say. A partial answer is never
    /// returned as a whole one: a job holding more processes than the query had room for is asked
    /// again with more.
    pub fn process_ids(&self) -> std::io::Result<Vec<u32>> {
        self.job.process_ids()
    }

    /// Returns how many processes the job has held in all, those that have ended included.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job will not say.
    #[cfg(feature = "testing")]
    pub fn total_processes(&self) -> std::io::Result<u32> {
        self.job.total_processes()
    }

    /// Ends every process the job holds, at once.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job will not be terminated.
    pub fn terminate(&self, code: u32) -> std::io::Result<()> {
        self.job.terminate(code)
    }
}

/// A job object this worker owns, holding one agent its broker launched and every process that
/// agent starts.
#[derive(Debug)]
pub struct AgentJob {
    job: Job,
    /// Whether the list of what the job holds is refused, for a case of a job that will not say.
    #[cfg(feature = "testing")]
    unreadable: std::sync::atomic::AtomicBool,
    /// Whether ending the job is refused, for a case of a job that will not end.
    #[cfg(feature = "testing")]
    unendable: std::sync::atomic::AtomicBool,
    /// How many times ending the job was asked for, those that were refused included.
    #[cfg(feature = "testing")]
    terminations: std::sync::atomic::AtomicU32,
}

impl AgentJob {
    /// Creates an agent's job: unnamed, breakaway disabled, and not kill-on-close.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job cannot be created or its limits cannot
    /// be set, and a failure of its own when the kernel reports that a child could break away.
    pub fn create() -> std::io::Result<Self> {
        let job = Job::create(0)?;
        // A job a child could leave would hold some of the agent's processes and not others, and a
        // process it did not hold would be taken for one that is not the agent's.
        if job.breakaway_permitted()? {
            return Err(std::io::Error::other(
                "the agent's job object would let a child break away from it",
            ));
        }
        Ok(Self {
            job,
            #[cfg(feature = "testing")]
            unreadable: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            unendable: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            terminations: std::sync::atomic::AtomicU32::new(0),
        })
    }

    /// Creates an agent's job that also carries user-interface restrictions, for this host's own
    /// tests: the innermost job of a launcher a restricted job holds.
    ///
    /// It is compiled away in every shipped build.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::create`] does, and the operating system's failure when the
    /// restrictions cannot be set.
    #[cfg(feature = "testing")]
    pub fn create_restricting(ui_restrictions: u32) -> std::io::Result<Self> {
        let created = Self::create()?;
        created.job.restrict_ui(ui_restrictions)?;
        Ok(created)
    }

    /// Creates a job of its own for a process this host owns alone, as a launch probe does (in no
    /// session's job) and an application server does (inside the session's job as well, which
    /// nests this one): unnamed, breakaway disabled, and kill-on-close with this the only handle to
    /// it. Nothing else ends what it holds. Closing that handle does, so a worker that dies takes
    /// the process and everything it started down with it.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job cannot be created or its limits cannot
    /// be set, and a failure of its own when the kernel does not report kill-on-close and no
    /// breakaway: a process this host could not end is not one it may start.
    pub fn create_owning() -> std::io::Result<Self> {
        let job = Job::create(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        if !job.kills_on_close()? {
            return Err(std::io::Error::other(
                "the agent's job object does not end what it holds when it is closed",
            ));
        }
        if job.breakaway_permitted()? {
            return Err(std::io::Error::other(
                "the agent's job object would let a child break away from it",
            ));
        }
        Ok(Self {
            job,
            #[cfg(feature = "testing")]
            unreadable: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            unendable: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            terminations: std::sync::atomic::AtomicU32::new(0),
        })
    }

    /// Returns the handle a process creation names this job by.
    pub(super) fn handle(&self) -> HANDLE {
        self.job.raw()
    }

    /// Returns whether a process is inside this job.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when it will not say.
    pub(super) fn holds_process(&self, process: &OwnedHandle) -> std::io::Result<bool> {
        self.job.holds(process.as_raw_handle().cast())
    }

    /// Puts a process this worker did not create into this job, and asks the kernel whether the
    /// job holds it.
    ///
    /// It is for a process another of the session's own processes created suspended, which this
    /// worker places before it is allowed to run: the process is already in the session's job, and
    /// a job nests inside the one it is in.
    ///
    /// # Errors
    ///
    /// Returns why the process cannot be opened, cannot be put in the job, or is not held by it
    /// afterwards.
    pub fn assign(&self, pid: u32) -> std::io::Result<()> {
        // SAFETY: the rights and the identifier are values; the call returns a handle this process
        // owns, or null.
        let raw = unsafe {
            OpenProcess(
                PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the call reported a handle this process owns and nothing else holds.
        let process = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        // SAFETY: both handles are open for the call: the job's is this object's own, and the
        // process's is the local above.
        let assigned =
            unsafe { AssignProcessToJobObject(self.job.raw(), process.as_raw_handle().cast()) };
        if assigned == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if self.job.holds(process.as_raw_handle().cast())? {
            Ok(())
        } else {
            Err(std::io::Error::other(
                "the job does not hold the process it was given",
            ))
        }
    }

    /// Returns whether this job holds `child`.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when it will not say.
    pub fn holds(&self, child: &super::launch::Child) -> std::io::Result<bool> {
        self.job.holds(child.as_raw_handle().cast())
    }

    /// Reads the process holding `pid` as a member of this job, or says it is not one, as
    /// [`SessionJob::member`] does for a session's job.
    #[must_use]
    pub fn member(&self, pid: u32) -> MemberReading {
        self.job.member(pid)
    }

    /// Returns whether this job still permits a child to break away from it.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the limits cannot be read.
    pub fn breakaway_permitted(&self) -> std::io::Result<bool> {
        self.job.breakaway_permitted()
    }

    /// Returns whether closing the last handle to this job ends the processes it holds.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the limits cannot be read.
    pub fn kills_on_close(&self) -> std::io::Result<bool> {
        self.job.kills_on_close()
    }

    /// Returns the user-interface restrictions the job sets, as the kernel reads them back: none
    /// for a job that does not restrict the desktop its processes make.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when they cannot be read.
    #[cfg(feature = "testing")]
    pub fn ui_restrictions(&self) -> std::io::Result<u32> {
        self.job.ui_restrictions()
    }

    /// Returns the identifiers of every process the job currently holds: the agent while it runs,
    /// and every process it started that is still running.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job will not say. A partial answer is never
    /// returned as a whole one.
    pub fn process_ids(&self) -> std::io::Result<Vec<u32>> {
        #[cfg(feature = "testing")]
        if self.unreadable.load(std::sync::atomic::Ordering::Acquire) {
            return Err(std::io::Error::other(
                "the job was made unreadable by a case",
            ));
        }
        self.job.process_ids()
    }

    /// Makes the job refuse to list what it holds, or lets it again, for this host's own tests: a
    /// job that will not say is what the ending reads as an enumeration that failed.
    ///
    /// It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn refuse_to_list(&self, refuse: bool) {
        self.unreadable
            .store(refuse, std::sync::atomic::Ordering::Release);
    }

    /// Makes the job refuse to be ended, or lets it again, for this host's own tests: a job that
    /// will not end is what the ending reads as a terminate that was refused.
    ///
    /// It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn refuse_to_end(&self, refuse: bool) {
        self.unendable
            .store(refuse, std::sync::atomic::Ordering::Release);
    }

    /// Returns how many times ending the job was asked for, those that `refuse_to_end` refused
    /// included, for a case that shows what did and did not try to end it.
    ///
    /// It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn terminations(&self) -> u32 {
        self.terminations.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Returns how many processes the job has held in all, those that have ended included.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job will not say.
    pub fn total_processes(&self) -> std::io::Result<u32> {
        self.job.total_processes()
    }

    /// Ends every process the job holds, at once.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the job will not be terminated.
    pub fn terminate(&self, code: u32) -> std::io::Result<()> {
        #[cfg(feature = "testing")]
        self.terminations
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        #[cfg(feature = "testing")]
        if self.unendable.load(std::sync::atomic::Ordering::Acquire) {
            return Err(std::io::Error::other(
                "the job was made unendable by a case",
            ));
        }
        self.job.terminate(code)
    }
}

/// An unnamed job object this worker holds the only handle to, and what it can be asked.
#[derive(Debug)]
struct Job {
    handle: OwnedHandle,
}

impl Job {
    /// Creates an unnamed job with these limit flags and no others.
    fn create(limit_flags: u32) -> std::io::Result<Self> {
        // SAFETY: both arguments are the documented "no security attributes, no name". The call
        // returns a handle this process owns, or null.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the call reported a handle this process owns and nothing else holds.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        let job = Self { handle };
        job.apply_limits(limit_flags)?;
        Ok(job)
    }

    /// Sets these limit flags and nothing else.
    fn apply_limits(&self, limit_flags: u32) -> std::io::Result<()> {
        // SAFETY: the structure is integers and pointers throughout, and all zeroes is the state
        // that means "no limit set", which is exactly what every field but the one below should be.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = limit_flags;
        // SAFETY: the handle is this object's own and open for the call; the structure is a local
        // this thread owns and its declared size is its own.
        let set = unsafe {
            SetInformationJobObject(
                self.raw(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .unwrap_or(0),
            )
        };
        if set == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Returns whether a process is inside this job.
    fn holds(&self, process: HANDLE) -> std::io::Result<bool> {
        let mut inside = 0_i32;
        // SAFETY: both handles are open for the call and the answer is a local this thread owns.
        let asked = unsafe { IsProcessInJob(process, self.raw(), &raw mut inside) };
        if asked == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(inside != 0)
    }

    /// Restricts the user interface of the processes this job holds, for a test.
    #[cfg(feature = "testing")]
    fn restrict_ui(&self, flags: u32) -> std::io::Result<()> {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions,
        };

        let restrictions = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: flags,
        };
        // SAFETY: the handle is this object's own and open for the call; the structure is a local
        // this thread owns and its declared size is its own.
        let set = unsafe {
            SetInformationJobObject(
                self.raw(),
                JobObjectBasicUIRestrictions,
                std::ptr::from_ref(&restrictions).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>()).unwrap_or(0),
            )
        };
        if set == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Reads the user-interface restrictions this job sets, for a test.
    #[cfg(feature = "testing")]
    fn ui_restrictions(&self) -> std::io::Result<u32> {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions,
        };

        let mut restrictions = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: 0,
        };
        // SAFETY: the handle is this object's own and open for the call; the structure is a local
        // this thread owns, filled by the call, and its declared size is its own.
        let read = unsafe {
            QueryInformationJobObject(
                self.raw(),
                JobObjectBasicUIRestrictions,
                std::ptr::from_mut(&mut restrictions).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>()).unwrap_or(0),
                std::ptr::null_mut(),
            )
        };
        if read == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(restrictions.UIRestrictionsClass)
    }

    /// Returns whether this job still permits a child to break away from it, as the kernel reads
    /// its limits back rather than as they were asked for.
    fn breakaway_permitted(&self) -> std::io::Result<bool> {
        let flags = self.limit_flags()?;
        Ok(flags & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK) != 0)
    }

    /// Returns whether closing the last handle to this job ends the processes it holds.
    fn kills_on_close(&self) -> std::io::Result<bool> {
        Ok(self.limit_flags()? & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0)
    }

    fn limit_flags(&self) -> std::io::Result<u32> {
        // SAFETY: as in `apply_limits`; the call fills the structure rather than reading it.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        let mut written = 0_u32;
        // SAFETY: the handle is this object's own and open for the call; the structure and the
        // count are locals this thread owns, and the declared size is the structure's own.
        let read = unsafe {
            QueryInformationJobObject(
                self.raw(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_mut(&mut limits).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .unwrap_or(0),
                &raw mut written,
            )
        };
        if read == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(limits.BasicLimitInformation.LimitFlags)
    }

    /// Reads the process holding `pid` as a member of this job, through one open handle.
    fn member(&self, pid: u32) -> MemberReading {
        // SAFETY: the rights and the identifier are values; the call returns a handle this process
        // owns, or null.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw.is_null() {
            let error = std::io::Error::last_os_error();
            return if error
                .raw_os_error()
                .and_then(|code| u32::try_from(code).ok())
                == Some(ERROR_INVALID_PARAMETER)
            {
                MemberReading::NotHeld
            } else {
                MemberReading::Unreadable(format!("pid {pid} could not be opened: {error}"))
            };
        }
        // SAFETY: the call reported a handle this process owns and nothing else holds.
        let process = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        match self.holds(process.as_raw_handle().cast()) {
            Ok(true) => {}
            Ok(false) => return MemberReading::NotHeld,
            Err(error) => {
                return MemberReading::Unreadable(format!(
                    "whether the job holds pid {pid} could not be read: {error}"
                ));
            }
        }
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: the handle is open for the call with the right it needs, and each pointer is to
        // a live local of the structure the call writes.
        let read = unsafe {
            GetProcessTimes(
                process.as_raw_handle().cast(),
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            )
        };
        if read == 0 {
            return MemberReading::Unreadable(format!(
                "the creation time of pid {pid} could not be read: {}",
                std::io::Error::last_os_error()
            ));
        }
        let created =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        // The wall clock in the unit a creation time is read in, which the reading is checked
        // against for plausibility.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_nanos() / 100).unwrap_or(u64::MAX)
            })
            .saturating_add(116_444_736_000_000_000);
        match kr_ipc::identity::windows_answer(
            pid,
            kr_ipc::identity::WindowsReading::Created(created),
            now,
        ) {
            kr_ipc::identity::ProcessQuery::Present(identity) => MemberReading::Held(identity),
            kr_ipc::identity::ProcessQuery::Gone => MemberReading::NotHeld,
            kr_ipc::identity::ProcessQuery::CannotEstablish(error) => {
                MemberReading::Unreadable(error.to_string())
            }
        }
    }

    /// Returns how many processes the job has held in all, those that have ended included.
    fn total_processes(&self) -> std::io::Result<u32> {
        // SAFETY: all zeroes is a structure of integers that the call fills in.
        let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is this object's own and open for the call, and the buffer is a local
        // this thread owns, with its own size declared.
        let read = unsafe {
            QueryInformationJobObject(
                self.raw(),
                JobObjectBasicAccountingInformation,
                (&raw mut accounting).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>())
                    .unwrap_or(u32::MAX),
                std::ptr::null_mut(),
            )
        };
        if read == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(accounting.TotalProcesses)
    }

    /// Returns the identifiers of every process the job currently holds, asking again with more
    /// room while the answer is partial.
    fn process_ids(&self) -> std::io::Result<Vec<u32>> {
        let mut capacity = FIRST_QUERY_CAPACITY;
        loop {
            match self.query_process_ids(capacity)? {
                Query::Complete(ids) => return Ok(ids),
                Query::Truncated { holds } if capacity < MAX_QUERY_CAPACITY => {
                    // Ask for what it said it holds, and a little more, because processes start
                    // between one query and the next.
                    capacity = holds.saturating_add(holds / 2).max(capacity * 2);
                    capacity = capacity.min(MAX_QUERY_CAPACITY);
                }
                Query::Truncated { holds } => {
                    return Err(std::io::Error::other(format!(
                        "the job holds {holds} processes, more than one query may ask for"
                    )));
                }
            }
        }
    }

    /// Asks once, with room for `capacity` identifiers.
    fn query_process_ids(&self, capacity: usize) -> std::io::Result<Query> {
        // One header followed by `capacity` identifiers. The declared structure carries the first
        // identifier itself, so the buffer is the header plus the rest.
        let header = std::mem::size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
        let extra = capacity.saturating_sub(1) * std::mem::size_of::<usize>();
        let mut buffer = vec![0_u8; header + extra];
        let mut written = 0_u32;
        // SAFETY: the handle is this object's own and open for the call. The buffer is a local
        // this thread owns, its declared length is its own, and the count is another local.
        let read = unsafe {
            QueryInformationJobObject(
                self.raw(),
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast(),
                u32::try_from(buffer.len()).unwrap_or(u32::MAX),
                &raw mut written,
            )
        };
        // A buffer too small is reported as a failure *and* fills in what fitted, so that one
        // failure is read as "ask again with more room" and every other one is a failure.
        let failure = (read == 0).then(std::io::Error::last_os_error);
        if let Some(failure) = &failure
            && !failure
                .raw_os_error()
                .and_then(|code| u32::try_from(code).ok())
                .is_some_and(|code| code == ERROR_MORE_DATA || code == ERROR_INSUFFICIENT_BUFFER)
        {
            return Err(std::io::Error::other(format!(
                "the job would not say which processes it holds: {failure}"
            )));
        }
        // SAFETY: the call filled the buffer this thread owns with a structure of this shape, and
        // the read is inside the allocation because the buffer is at least one header long.
        let list = unsafe {
            std::ptr::read_unaligned(buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>())
        };
        let holds = usize::try_from(list.NumberOfAssignedProcesses).unwrap_or(0);
        let returned = usize::try_from(list.NumberOfProcessIdsInList).unwrap_or(0);
        if returned > capacity {
            // The operating system reported more than it had room for, which is not an answer.
            return Ok(Query::Truncated { holds });
        }
        let mut ids = Vec::with_capacity(returned);
        for index in 0..returned {
            let offset = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
                + index * std::mem::size_of::<usize>();
            if offset + std::mem::size_of::<usize>() > buffer.len() {
                break;
            }
            // SAFETY: the offset and the size are inside the buffer this thread owns, which the
            // check above establishes, and an identifier is a plain integer.
            let value =
                unsafe { std::ptr::read_unaligned(buffer.as_ptr().add(offset).cast::<usize>()) };
            if let Ok(pid) = u32::try_from(value) {
                ids.push(pid);
            }
        }
        if holds > returned || ids.len() != returned || failure.is_some() {
            // Either the job holds more than it reported, or the buffer did not carry every entry
            // the header counted. Both are a partial answer, and a partial answer is never
            // returned as a whole one.
            return Ok(Query::Truncated {
                holds: holds.max(returned),
            });
        }
        Ok(Query::Complete(ids))
    }

    /// Ends every process the job holds, at once.
    fn terminate(&self, code: u32) -> std::io::Result<()> {
        // SAFETY: the handle is this object's own and open for the call.
        let ended = unsafe { TerminateJobObject(self.raw(), code) };
        if ended == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle().cast()
    }
}

/// The job each live session's root shell is held by, found by that shell's identifier.
///
/// The ownership boundary is established from the root shell's identity, after the launch and
/// away from the terminal that performed it, so the two need somewhere to meet. This is that
/// place. The reference is weak on purpose: the job is kill-on-close, so a strong one left here
/// would keep a closed session's processes alive for the rest of the worker's life.
static JOBS: OnceLock<Mutex<BTreeMap<u32, Weak<SessionJob>>>> = OnceLock::new();

fn registry() -> &'static Mutex<BTreeMap<u32, Weak<SessionJob>>> {
    JOBS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Records that `root` is held by `job`, and forgets every session whose job has gone.
pub fn record(root: u32, job: &Arc<SessionJob>) {
    let mut jobs = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    jobs.retain(|_, held| held.strong_count() > 0);
    jobs.insert(root, Arc::downgrade(job));
}

/// Returns the job holding the session whose root shell is `root`, while that session is live.
#[must_use]
pub fn holding(root: u32) -> Option<Arc<SessionJob>> {
    let jobs = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    jobs.get(&root).and_then(Weak::upgrade)
}

/// The job each agent this worker launched was started in, found by that agent's start identity.
///
/// The agent is started where the broker's launch is, and placed where a caller is verified, so the
/// two need somewhere to meet, as a session's root shell and its boundary do. The reference is
/// strong and kept until the broker lets it go with [`release_agent`], when the last instance that
/// names the agent ends: the job of a launched agent is not kill-on-close, so keeping it keeps no
/// process alive, and the broker asks about an agent only for as long as one of its instances
/// lasts. The job of an application server is kill-on-close ([`AgentJob::create_owning`]): the
/// kept reference is then one of the handles that hold what it started. A server whose retirement
/// found its job empty lets the reference go with [`release_agent`] at once; one whose retirement
/// left something running, or could not tell, keeps it until this worker ends, because it is the
/// handle that ends what is left. It costs one handle for each agent with a live instance, and for
/// each server that was not retired empty.
static AGENTS: OnceLock<Mutex<Vec<KeptAgent>>> = OnceLock::new();

/// One launched agent and the job it was started in.
struct KeptAgent {
    agent: ProcessStartIdentity,
    job: Arc<AgentJob>,
}

fn agents() -> &'static Mutex<Vec<KeptAgent>> {
    AGENTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Records that `agent` was started in `job`.
pub fn keep_agent(agent: ProcessStartIdentity, job: Arc<AgentJob>) {
    let mut kept = agents()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    kept.retain(|recorded| recorded.agent != agent);
    kept.push(KeptAgent { agent, job });
}

/// Forgets the job `agent` was started in.
///
/// Nothing is placed under the agent afterwards: a process it started is found in no job this
/// worker keeps. Closing the handle ends nothing for a launched agent, whose job is not
/// kill-on-close. For an application server the handle may be the last one to a kill-on-close job,
/// and closing the last handle ends what the job holds. Forgetting an agent that was never kept
/// changes nothing.
pub fn release_agent(agent: &ProcessStartIdentity) {
    let mut kept = agents()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    kept.retain(|recorded| recorded.agent != *agent);
}

/// Returns the job `agent` was started in, or None when this worker did not start it in one.
#[must_use]
pub fn agent_job(agent: &ProcessStartIdentity) -> Option<Arc<AgentJob>> {
    let kept = agents()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    kept.iter()
        .find(|recorded| recorded.agent == *agent)
        .map(|recorded| Arc::clone(&recorded.job))
}

/// What one query of the job's process list produced.
enum Query {
    /// Every identifier the job holds.
    Complete(Vec<u32>),
    /// The job holds more than the query had room for.
    Truncated {
        /// How many it says it holds.
        holds: usize,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_job_kills_on_close_and_refuses_breakaway() {
        // What the kernel says the limits are, rather than what was asked for. The behaviour those
        // limits name is checked by `closing_the_last_handle_ends_what_the_job_holds` in
        // `crates/kr-worker/tests/windows.rs`, which needs a process to hold.
        let job = SessionJob::create().expect("a job");
        assert!(
            job.kills_on_close().expect("the limits"),
            "closing the last handle ends what the job holds"
        );
        assert!(
            !job.breakaway_permitted().expect("the limits"),
            "a child cannot leave the job by asking"
        );
    }

    #[test]
    fn an_empty_job_holds_nothing() {
        let job = SessionJob::create().expect("a job");
        assert!(job.process_ids().expect("the process list").is_empty());
    }

    /// A program in the system directory, which every Windows machine has.
    fn system_program(name: &str) -> std::path::PathBuf {
        std::path::Path::new(&std::env::var_os("SystemRoot").expect("a system directory"))
            .join("System32")
            .join(name)
    }

    /// Starts `program` in `job` with no streams, as a launch does.
    fn start_in(job: &AgentJob, name: &str, arguments: &[&str]) -> super::super::launch::Child {
        let arguments: Vec<String> = arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect();
        super::super::launch::start(&super::super::launch::Spec {
            program: &system_program(name),
            arguments: &arguments,
            directory: &std::env::temp_dir(),
            environment: &super::super::launch::Environment::of_this_process_with(&[])
                .expect("an environment"),
            session: None,
            agent: job,
            stdin: super::super::launch::Stdio::Null,
            stdout: super::super::launch::Stdio::Null,
            stderr: super::super::launch::Stdio::Null,
        })
        .expect("the agent starts")
    }

    /// A process that starts one of its own and waits, far longer than any test takes: `cmd.exe`
    /// running `ping`, both on every Windows machine. The test ends both.
    fn an_agent_with_a_child(job: &AgentJob) -> super::super::launch::Child {
        start_in(job, "cmd.exe", &["/d", "/c", "ping -n 600 127.0.0.1 > NUL"])
    }

    /// A process a test started, ended when the test ends, however it ends: with everything in its
    /// job while the test still holds that job, and on its own otherwise.
    struct Started<'a> {
        job: Option<&'a AgentJob>,
        agent: super::super::launch::Child,
    }

    impl Drop for Started<'_> {
        fn drop(&mut self) {
            if let Some(job) = self.job {
                let _ = job.terminate(1);
            } else {
                let _ = self.agent.kill();
            }
            let _ = self.agent.wait();
        }
    }

    /// Waits until `job` holds at least `count` processes, and returns them.
    fn held_by_at_least(job: &AgentJob, count: usize) -> Vec<u32> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let held = job.process_ids().expect("the job's process list");
            if held.len() >= count {
                return held;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the job still holds only {held:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn an_agent_job_refuses_breakaway_and_ends_nothing_when_it_closes() {
        let job = AgentJob::create().expect("a job");
        assert!(
            !job.breakaway_permitted().expect("the limits"),
            "a child cannot leave the job by asking"
        );
        assert!(
            !job.kills_on_close().expect("the limits"),
            "the job records the agent's processes and does not own them"
        );
    }

    #[test]
    fn an_agent_and_every_process_it_starts_are_held_by_its_job() {
        let job = AgentJob::create().expect("a job");
        let started = Started {
            agent: an_agent_with_a_child(&job),
            job: Some(&job),
        };
        assert!(
            job.holds(&started.agent).expect("the job says"),
            "the agent is in it"
        );
        // The agent's own child joins it without being put there, and this process never does.
        let held = held_by_at_least(&job, 2);
        assert!(held.contains(&started.agent.id()), "the job holds {held:?}");
        assert!(
            !held.contains(&std::process::id()),
            "the worker is never in an agent's job: {held:?}"
        );
    }

    #[test]
    fn closing_an_agent_job_leaves_the_agent_running() {
        let job = AgentJob::create().expect("a job");
        let mut started = Started {
            agent: start_in(&job, "ping.exe", &["-n", "600", "127.0.0.1"]),
            job: None,
        };
        drop(job);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            started
                .agent
                .try_wait()
                .expect("the agent's status")
                .is_none(),
            "closing the job ended the agent"
        );
    }

    #[test]
    fn an_agent_job_is_found_by_the_agent_it_was_started_for() {
        let agent = ProcessStartIdentity::new(
            0xF000_0003,
            kr_protocol::identity::ProcessStartSource::WindowsProcessCreationTime,
            17,
        );
        assert!(agent_job(&agent).is_none(), "nothing was started for it");
        let job = Arc::new(AgentJob::create().expect("a job"));
        keep_agent(agent.clone(), Arc::clone(&job));
        assert!(agent_job(&agent).is_some_and(|found| Arc::ptr_eq(&found, &job)));
        let mut again = agent;
        again.start_value = kr_protocol::scalars::U64::new(18);
        assert!(
            agent_job(&again).is_none(),
            "the same identifier started again is another process"
        );
    }

    #[test]
    fn a_released_agent_is_placed_through_no_job_and_the_others_are_kept() {
        let source = kr_protocol::identity::ProcessStartSource::WindowsProcessCreationTime;
        let released = ProcessStartIdentity::new(0xF000_0004, source, 17);
        let kept = ProcessStartIdentity::new(0xF000_0005, source, 17);
        let released_job = Arc::new(AgentJob::create().expect("a job"));
        let kept_job = Arc::new(AgentJob::create().expect("a job"));
        keep_agent(released.clone(), Arc::clone(&released_job));
        keep_agent(kept.clone(), Arc::clone(&kept_job));

        release_agent(&released);
        assert!(
            agent_job(&released).is_none(),
            "a released agent is placed through no job"
        );
        assert_eq!(
            Arc::strong_count(&released_job),
            1,
            "and nothing but this test holds its job any more"
        );
        assert!(
            agent_job(&kept).is_some_and(|found| Arc::ptr_eq(&found, &kept_job)),
            "another agent's job is kept"
        );
        release_agent(&released);
        assert!(
            agent_job(&kept).is_some(),
            "releasing an agent twice changes nothing else"
        );
        release_agent(&kept);
        assert!(agent_job(&kept).is_none());
    }

    #[test]
    fn a_recorded_job_is_found_by_its_root_and_forgotten_when_it_closes() {
        let root = 0xF000_0001;
        let job = Arc::new(SessionJob::create().expect("a job"));
        record(root, &job);
        assert!(holding(root).is_some(), "the boundary finds the job");
        drop(job);
        assert!(
            holding(root).is_none(),
            "a closed session's job is not kept alive by the record of it"
        );
    }
}
