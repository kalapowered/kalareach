//! The machine's table of processes, shared by the cases of one test program.
//!
//! The library looks at the table for every case that writes a terminal application's settings: a
//! process that runs under the application's name makes a change wait for it. A case that starts one
//! (a copy of `sleep` under the name) changes what every other case of the test program finds, and
//! `cargo test` runs the cases of one program at once, on several threads.
//!
//! A case that depends on the table holds [`Table::look`] for as long as it does. A case that starts a
//! program under an application's name holds [`Table::alone`] for as long as the program runs: it
//! waits until no case looks, and no case looks while it holds. Cases that look never wait for one
//! another, and a case that holds a second look while another case waits to be alone is not held up
//! by that case, so a case that makes two people cannot hold itself. `nextest` runs each case in a
//! process of its own and has the same rule in `.config/nextest.toml`.

// Each test program that includes this file uses the part of it that it needs, so a function
// another program uses is dead code from this one's point of view.
#![allow(dead_code)]

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Who holds the table.
struct Holders {
    /// How many cases look at the table.
    looking: usize,
    /// Whether a case that started a program holds it.
    alone: bool,
}

/// A table of processes and the cases that hold it.
pub struct Table {
    holders: Mutex<Holders>,
    changed: Condvar,
}

/// The table of the machine this test program runs on.
pub static MACHINE: Table = Table::new();

/// A case's hold on a table. It lets go when it is dropped.
#[must_use = "the table is held until this is dropped"]
pub struct Hold<'a> {
    table: &'a Table,
    alone: bool,
}

impl Table {
    /// A table that no case holds.
    pub const fn new() -> Self {
        Self {
            holders: Mutex::new(Holders {
                looking: 0,
                alone: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn holders(&self) -> MutexGuard<'_, Holders> {
        self.holders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, holders: MutexGuard<'a, Holders>) -> MutexGuard<'a, Holders> {
        self.changed
            .wait(holders)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Holds the table as a case that depends on it: waits while a case that started a program
    /// holds it, and waits for nothing else.
    pub fn look(&self) -> Hold<'_> {
        let mut holders = self.holders();
        while holders.alone {
            holders = self.wait(holders);
        }
        holders.looking += 1;
        Hold {
            table: self,
            alone: false,
        }
    }

    /// Holds the table as a case that starts a program: waits until no case looks and none is alone.
    pub fn alone(&self) -> Hold<'_> {
        let mut holders = self.holders();
        while holders.alone || holders.looking > 0 {
            holders = self.wait(holders);
        }
        holders.alone = true;
        Hold {
            table: self,
            alone: true,
        }
    }
}

impl Hold<'_> {
    /// Whether this is the hold of a case that starts a program.
    pub const fn is_alone(&self) -> bool {
        self.alone
    }
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        {
            let mut holders = self.table.holders();
            if self.alone {
                holders.alone = false;
            } else {
                holders.looking -= 1;
            }
        }
        self.table.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Duration;

    use super::Table;

    /// How long a case waits to be sure that a hold is refused.
    const STILL: Duration = Duration::from_millis(300);

    /// How long a case waits for a hold that it expects to be given.
    const CEILING: Duration = Duration::from_secs(20);

    /// A case that starts a program is not let in while a case looks, and is let in when none does.
    #[test]
    fn a_case_that_starts_a_program_waits_until_no_case_looks() {
        static TABLE: Table = Table::new();
        let looking = TABLE.look();
        let (granted, heard) = mpsc::channel();
        std::thread::spawn(move || {
            let alone = TABLE.alone();
            let _ = granted.send(());
            drop(alone);
        });
        assert_eq!(
            heard.recv_timeout(STILL),
            Err(RecvTimeoutError::Timeout),
            "a program was started while a case looked at the table"
        );
        drop(looking);
        heard
            .recv_timeout(CEILING)
            .expect("the case was let in once no case looked");
    }

    /// A case that looks is not let in while a case that started a program holds the table, and is
    /// let in when that case has let go.
    #[test]
    fn a_case_that_looks_waits_while_a_program_runs() {
        static TABLE: Table = Table::new();
        let alone = TABLE.alone();
        assert!(alone.is_alone());
        let (granted, heard) = mpsc::channel();
        std::thread::spawn(move || {
            let looking = TABLE.look();
            let _ = granted.send(looking.is_alone());
        });
        assert_eq!(
            heard.recv_timeout(STILL),
            Err(RecvTimeoutError::Timeout),
            "a case looked at the table while a program ran"
        );
        drop(alone);
        assert_eq!(
            heard.recv_timeout(CEILING),
            Ok(false),
            "the case looked once the program was gone"
        );
    }

    /// Two cases that start programs do not run together.
    #[test]
    fn two_cases_that_start_programs_do_not_run_together() {
        static TABLE: Table = Table::new();
        let first = TABLE.alone();
        let (granted, heard) = mpsc::channel();
        std::thread::spawn(move || {
            let second = TABLE.alone();
            let _ = granted.send(());
            drop(second);
        });
        assert_eq!(
            heard.recv_timeout(STILL),
            Err(RecvTimeoutError::Timeout),
            "two programs were started at once"
        );
        drop(first);
        heard
            .recv_timeout(CEILING)
            .expect("the second case was let in once the first had let go");
    }

    /// Cases that look do not wait for one another, even while a case that starts a program waits for
    /// them: a case that holds a look and takes a second one is not held up by that case.
    #[test]
    fn a_case_that_looks_is_not_held_up_by_one_that_waits_to_start_a_program() {
        static TABLE: Table = Table::new();
        let first = TABLE.look();
        let (starting, started) = mpsc::channel();
        std::thread::spawn(move || {
            let alone = TABLE.alone();
            let _ = starting.send(());
            drop(alone);
        });
        assert_eq!(
            started.recv_timeout(STILL),
            Err(RecvTimeoutError::Timeout),
            "the case that starts a program waits for the one that looks"
        );
        let (granted, heard) = mpsc::channel();
        std::thread::spawn(move || {
            let second = TABLE.look();
            let _ = granted.send(());
            drop(second);
        });
        heard
            .recv_timeout(CEILING)
            .expect("a second look was given while a program waited to start");
        drop(first);
        started
            .recv_timeout(CEILING)
            .expect("the program was started once the looks had ended");
    }
}
