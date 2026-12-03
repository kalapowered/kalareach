//! The daemon the standalone start made, asked after without being collected.
//!
//! A process number belongs to one process from its start until the process that started it
//! collects its end, and it can be given to another process from then on. What a record says of
//! the daemon's number is therefore worth something only while the daemon has not been collected,
//! so the start asks whether the daemon has ended in a way that leaves it uncollected, reads and
//! compares what it needs while it still holds the number, and collects it afterwards.

use std::process::{Child, ExitStatus};

use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

/// What the question of whether a child has ended found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Probe {
    /// The child runs: its number is its own.
    Running,
    /// The child has ended and is not collected: its number is still its own, and stays so until
    /// it is collected.
    Ended,
    /// Nothing can be said of the number: the system has no such child to wait for (another
    /// collector took it, or the end of a child is collected by the system where the signal that
    /// says so is ignored), or the child was collected here.
    Lost,
}

/// A child this command started, with the question of whether it has ended asked in a way that
/// does not collect it.
pub(super) struct Uncollected {
    child: Child,
    /// How the child ended, once it was collected here.
    status: Option<ExitStatus>,
}

impl Uncollected {
    /// Holds `child`, which has not been collected.
    pub(super) const fn new(child: Child) -> Self {
        Self {
            child,
            status: None,
        }
    }

    /// The child's process number.
    pub(super) fn id(&self) -> u32 {
        self.child.id()
    }

    /// Whether the child runs, or has ended and is still uncollected, or neither can be said.
    ///
    /// An ended child is left as it is: asking again gives the same answer, and the number is the
    /// child's own until [`Self::collect`] is called.
    pub(super) fn probe(&self) -> Probe {
        if self.status.is_some() {
            return Probe::Lost;
        }
        let Some(pid) = i32::try_from(self.child.id()).ok().and_then(Pid::from_raw) else {
            return Probe::Lost;
        };
        loop {
            match waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            ) {
                Ok(Some(_)) => return Probe::Ended,
                Ok(None) => return Probe::Running,
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return Probe::Lost,
            }
        }
    }

    /// Collects the child where it has ended and says how it ended; the same answer after the first.
    /// A child that runs, or one the system has no longer to give, has no status to say.
    pub(super) fn collect(&mut self) -> Option<ExitStatus> {
        if self.status.is_none() {
            self.status = self.child.try_wait().ok().flatten();
        }
        self.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the system says of the child at once, leaving it as it is.
    fn raw(pid: u32) -> rustix::io::Result<bool> {
        let pid = Pid::from_raw(i32::try_from(pid).expect("a process number")).expect("not zero");
        waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        )
        .map(|found| found.is_some())
    }

    /// A child that has ended and been left uncollected stays uncollected by the question, and is
    /// collected by the call that collects it, with the status it ended with. The child is a real
    /// process, and the system is asked about it directly, so the case holds on every system the
    /// start runs on.
    #[test]
    fn a_probe_leaves_an_ended_child_uncollected_and_the_collection_after_it_succeeds() {
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .spawn()
            .expect("a child that ends at once");
        let mut watched = Uncollected::new(child);
        let pid = watched.id();
        // Waits for the end through the system, without collecting: no delay decides the case.
        let waited = waitid(
            WaitId::Pid(
                Pid::from_raw(i32::try_from(pid).expect("a process number")).expect("not zero"),
            ),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )
        .expect("the child is waited for")
        .is_some();
        assert!(waited, "the child ended");

        assert_eq!(watched.probe(), Probe::Ended);
        assert_eq!(
            raw(pid),
            Ok(true),
            "the question left the child uncollected: the system still has its end to give"
        );
        assert_eq!(
            watched.probe(),
            Probe::Ended,
            "and gives the same answer again"
        );

        let status = watched
            .collect()
            .expect("the collection after the question succeeds");
        assert_eq!(
            status.code(),
            Some(7),
            "with the status the child ended with"
        );
        assert_eq!(
            raw(pid),
            Err(rustix::io::Errno::CHILD),
            "the collection took the child's end"
        );
        assert_eq!(
            watched.collect(),
            Some(status),
            "the same answer after the first"
        );
        assert_eq!(
            watched.probe(),
            Probe::Lost,
            "nothing is said of a number after its collection"
        );
    }
}
