//! The closed list of operations that go through the helper.
//!
//! Each is a function that returns a job: a closure that owns its inputs and takes the caller's
//! deadline, for [`crate::helper::Helper`] to run on its thread. A job reads the clock when it
//! starts and does nothing after the deadline; it takes each lock with the time that is left and
//! reads the clock again once it holds the lock; and it starts no further effect after the
//! deadline. What a job makes that its caller no longer waits for has an owner that ends it, named
//! with each operation. A disposal is the helper's own, [`crate::helper::Reservation::dispose`].
//!
//! A job here answers whether its deadline had not passed when it began.

#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::helper::Within;
#[cfg(unix)]
use crate::helper::{COLLECT_WAIT, Ends};
#[cfg(unix)]
use crate::inheriting::{START_LOCK_WAIT, inheriting_by};

/// Makes the private folder of an admission, writes its files and reads the launcher's identity.
/// It can wait on the file system. What it makes late is removed by its recorded path.
#[expect(
    dead_code,
    reason = "the admission of a launcher presses its folder through the helper"
)]
pub(crate) fn press() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Checks an image against the hash it is expected to have. It reads files. It leaves nothing
/// behind.
#[expect(
    dead_code,
    reason = "the admission of a launcher checks its image through the helper"
)]
pub(crate) fn verify() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Copies an image and hashes the copy. It can wait on the file system. The temporary file it
/// makes late is removed by the name it made.
#[expect(
    dead_code,
    reason = "the admission of a launcher copies its image through the helper"
)]
pub(crate) fn copy() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Reads a process's lineage, checks its image and reads its control group. It reads from the
/// kernel and from files. It leaves nothing behind.
#[expect(
    dead_code,
    reason = "the launcher's gated child is placed through the helper"
)]
pub(crate) fn lineage() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and records a root in it. It can wait for the lock. The root it
/// inserts late is ended by the closure that owns the run and retired by the daemon.
#[expect(
    dead_code,
    reason = "the run records its agent's root through the helper"
)]
pub(crate) fn record() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and reads what runs below the agent. It can wait for the lock.
#[expect(
    dead_code,
    reason = "the run's ending reads what runs below the agent through the helper"
)]
pub(crate) fn below() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and reads whether a process has left. It can wait for the lock.
#[expect(
    dead_code,
    reason = "the run's ending asks whether a process has left through the helper"
)]
pub(crate) fn left() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// Takes the session's lock and retires the run's backend. It can wait for the lock.
#[expect(
    dead_code,
    reason = "the run's ending retires its backend through the helper"
)]
pub(crate) fn retired() -> impl FnOnce(Within) -> bool + Send + 'static {
    |within| !within.passed()
}

/// A process that a creation started, with the identity the kernel gave it.
#[cfg(unix)]
pub(crate) struct Started {
    pub(crate) child: tokio::process::Child,
    pub(crate) identity: kr_protocol::identity::ProcessStartIdentity,
}

#[cfg(unix)]
impl Ends for Started {
    fn end(&mut self) {
        end_and_collect(&mut self.child);
    }
}

/// Ends `child` by its handle and waits for the kernel to let go of it, no longer than
/// [`COLLECT_WAIT`].
#[cfg(unix)]
fn end_and_collect(child: &mut tokio::process::Child) {
    // A process that is gone already is not a failure.
    let _ = child.start_kill();
    let by = Instant::now() + COLLECT_WAIT;
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < by => std::thread::sleep(Duration::from_millis(20)),
            _ => break,
        }
    }
}

/// Starts the agent's process under the lock that keeps a start from inheriting a descriptor, and
/// reads its identity. The exec can wait. The child it makes late is ended by its handle and
/// collected by the closure that made it.
#[cfg(unix)]
pub(crate) fn create(
    mut command: tokio::process::Command,
    runtime: tokio::runtime::Handle,
) -> impl FnOnce(Within) -> Result<Started, String> + Send + 'static {
    move |within| {
        // Tokio's command registers its child with the runtime, so the runtime is entered first.
        let _entered = runtime.enter();
        let program = command.as_std().get_program().to_owned();
        let shown = program.to_string_lossy().into_owned();
        let by = within.deadline().min(Instant::now() + START_LOCK_WAIT);
        let guard = inheriting_by(by).map_err(|_| {
            format!("{shown} could not be started: no start could be made before the deadline")
        })?;
        #[cfg(feature = "testing")]
        seams::before_spawn(&program);
        let spawned = command.spawn();
        // The lock goes with the call that created the process, not with the read of its identity.
        drop(guard);
        #[cfg(feature = "testing")]
        seams::before_identity(&program);
        let mut child =
            spawned.map_err(|error| format!("{shown} could not be started: {error}"))?;
        let identity = match child.id().map(kr_ipc::identity::started_process_identity) {
            Some(Ok(identity)) => identity,
            Some(Err(error)) => {
                end_and_collect(&mut child);
                return Err(format!(
                    "the server started cannot be read, so it was ended: {error}"
                ));
            }
            None => return Err("the server ended as it started".to_owned()),
        };
        Ok(Started { child, identity })
    }
}

/// Where a harness holds a creation still, one place before the process is started and one after
/// it has been, for the creations of one program.
#[cfg(all(unix, feature = "testing"))]
pub(crate) mod seams {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, PoisonError};

    use crate::testing::Pause;

    /// The places a creation of one program is held at.
    #[derive(Debug, Default, Clone)]
    pub struct CreationSeams {
        /// Held after the start lock is taken and before the process is started.
        pub before_spawn: Option<Arc<Pause>>,
        /// Held after the start lock is dropped and before the process's identity is read.
        pub before_identity: Option<Arc<Pause>>,
    }

    static INSTALLED: Mutex<Vec<(PathBuf, CreationSeams)>> = Mutex::new(Vec::new());

    /// The seams of the creations of one program, until this is dropped.
    #[derive(Debug)]
    pub struct Installed {
        program: PathBuf,
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            let mut installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
            installed.retain(|(program, _)| *program != self.program);
        }
    }

    /// Holds the creations of `program` at `seams`.
    pub fn install(program: &Path, seams: CreationSeams) -> Installed {
        let mut installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
        installed.push((program.to_path_buf(), seams));
        Installed {
            program: program.to_path_buf(),
        }
    }

    fn of(program: &OsStr) -> Option<CreationSeams> {
        let installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
        installed
            .iter()
            .find(|(held, _)| held.as_os_str() == program)
            .map(|(_, seams)| seams.clone())
    }

    /// Called by a creation just before it starts `program`.
    pub(crate) fn before_spawn(program: &OsStr) {
        if let Some(pause) = of(program).and_then(|seams| seams.before_spawn) {
            pause.hold();
        }
    }

    /// Called by a creation once `program` is started and the start lock is dropped.
    pub(crate) fn before_identity(program: &OsStr) {
        if let Some(pause) = of(program).and_then(|seams| seams.before_identity) {
            pause.hold();
        }
    }
}

/// Notes that the ending forced a process. Nobody waits for a note.
#[expect(
    dead_code,
    reason = "the run's ending notes a forced process through the helper"
)]
pub(crate) fn forced() -> impl FnOnce() + Send + 'static {
    || {}
}

/// Notes that the ending could not signal a process. Nobody waits for a note.
#[expect(
    dead_code,
    reason = "the run's ending notes an unsignalled process through the helper"
)]
pub(crate) fn unsignalled() -> impl FnOnce() + Send + 'static {
    || {}
}
