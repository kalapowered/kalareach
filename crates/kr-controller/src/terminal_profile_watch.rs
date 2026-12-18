//! The watch that makes a terminal profile change that waits for its program to quit.
//!
//! An install or a removal that meets a running Terminal, iTerm2 or Konsole is recorded as pending,
//! because the program rewrites its settings when it ends. The host looks at the record every few
//! seconds, and when a program with a pending change is not running it runs `kr host
//! terminal-profile apply` once for that exit. The record is a store that commands write: the host
//! only reads it, and the command takes the writers' lock and the permit as every command does.
//!
//! The command finds its roots by itself, as a window does, and the watch gives it none. It runs
//! only where this host's roots are the person's own: a host that runs with a state folder of its
//! own would have the command work on another record, so there nothing is run and the log says why.
//!
//! One try is made for each exit. A program seen running again is forgotten, so a change that
//! failed is tried again at the next exit, and at the host's next start.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use kr_ipc::paths::HostPaths;
use kr_shell_integration::host::terminal_profile::record::ProfileRecord;
use kr_shell_integration::host::terminal_profile::{self as profile, ProfileTerminal};

/// How often the record is looked at.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// How long one `apply` may take: it waits for the writers' lock (up to 30 seconds), makes the trial
/// session of a default that waited (a create of up to 90 seconds and a close of up to 20), and
/// bounds each call it makes to the program's settings.
const APPLY_LIMIT: Duration = Duration::from_secs(300);

/// Which programs have been tried since they were last seen running.
#[derive(Debug, Default)]
struct Watch {
    tried: HashSet<ProfileTerminal>,
}

impl Watch {
    /// The programs to try now: each one that has a change waiting, is not running and has not been
    /// tried since it last was. A program with no change waiting is forgotten.
    fn look(
        &mut self,
        waiting: &[ProfileTerminal],
        running: impl Fn(ProfileTerminal) -> bool,
    ) -> Vec<ProfileTerminal> {
        self.tried.retain(|terminal| waiting.contains(terminal));
        let mut ready = Vec::new();
        for terminal in waiting {
            if running(*terminal) {
                self.tried.remove(terminal);
            } else if self.tried.insert(*terminal) {
                ready.push(*terminal);
            }
        }
        ready
    }
}

/// The programs the record holds a change for that waits. A record that cannot be read names none:
/// `kr host terminal-profile status` says why.
fn waiting_changes(record: &ProfileRecord) -> Vec<ProfileTerminal> {
    record
        .profiles()
        .map(|profiles| {
            profiles
                .into_iter()
                .filter(|profile| profile.pending.is_some())
                .map(|profile| profile.terminal)
                .collect()
        })
        .unwrap_or_default()
}

/// The `kr` of this host's own release: the command that applies a change reads what that release
/// wrote.
fn own_kr() -> PathBuf {
    kr_ipc::install::this_process().map_or_else(
        |_| PathBuf::from("kr"),
        |running| running.own(kr_ipc::install::Program::Kr),
    )
}

/// Why nothing is run where this host's roots are not the person's own.
const NOT_OWN_ROOTS: &str = "no terminal profile change is made and no default is made, because \
                             this host runs with its own state folder";

/// Runs `apply`, which is the command that finds its roots by itself, where `paths` are the roots
/// it finds. Where they are not, `apply` is dropped unrun and the reason is returned.
async fn run_where_own(
    paths: &HostPaths,
    apply: impl std::future::Future<Output = ()>,
) -> Result<(), &'static str> {
    if !paths.are_the_defaults() {
        return Err(NOT_OWN_ROOTS);
    }
    apply.await;
    Ok(())
}

/// What one look does with the programs it found ready: nothing for none, and for some `apply`, run
/// only where the roots are the person's own. Returns why `apply` was not run where they are not.
async fn act_on(
    ready: &[ProfileTerminal],
    paths: &HostPaths,
    apply: impl std::future::Future<Output = ()>,
) -> Option<&'static str> {
    if ready.is_empty() {
        return None;
    }
    run_where_own(paths, apply).await.err()
}

/// Starts the watch, which runs until the host goes.
pub(crate) fn start(paths: HostPaths) {
    tokio::spawn(async move {
        let record = ProfileRecord::in_state_directory(paths.state_root());
        let mut watch = Watch::default();
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let mut taken = std::mem::take(&mut watch);
            let looked = record.clone();
            let Ok((returned, ready)) = tokio::task::spawn_blocking(move || {
                let waiting = waiting_changes(&looked);
                let ready = taken.look(&waiting, profile::must_wait);
                (taken, ready)
            })
            .await
            else {
                return;
            };
            watch = returned;
            let not_run = act_on(&ready, &paths, async {
                if let Ok(program) = tokio::task::spawn_blocking(own_kr).await {
                    apply(&program).await;
                }
            })
            .await;
            if let Some(why) = not_run {
                eprintln!("kr-controller: {why}");
            }
        }
    });
}

/// The line the host's log keeps of one run of the command: how it ended and what it said on each
/// output. A run that is refused before it says a line leaves its reason on the error output.
fn apply_said(output: &std::process::Output) -> String {
    format!(
        "kr-controller: kr host terminal-profile apply ended ({}); it said: {}; it reported: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

/// Runs `kr host terminal-profile apply`, and keeps what it said in the host's log: nobody else
/// reads it.
async fn apply(program: &std::path::Path) {
    let run = tokio::process::Command::new(program)
        .args(["host", "terminal-profile", "apply"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(APPLY_LIMIT, run).await {
        Ok(Ok(output)) => eprintln!("{}", apply_said(&output)),
        Ok(Err(error)) => {
            eprintln!("kr-controller: a terminal profile change could not be applied: {error}");
        }
        Err(_) => eprintln!("kr-controller: a terminal profile change did not end in time"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TERMINAL: ProfileTerminal = ProfileTerminal::AppleTerminal;
    const KONSOLE: ProfileTerminal = ProfileTerminal::Konsole;

    /// A change waits for a program that runs, and is tried once when it quits: not again while it
    /// stays down, and again at the next exit.
    #[test]
    fn a_waiting_change_is_tried_once_for_each_exit_of_its_program() {
        let mut watch = Watch::default();
        let waiting = [TERMINAL];
        assert!(watch.look(&waiting, |_| true).is_empty(), "it runs");
        assert_eq!(watch.look(&waiting, |_| false), vec![TERMINAL], "it quit");
        assert!(
            watch.look(&waiting, |_| false).is_empty(),
            "one try for the exit, whatever it came to"
        );
        assert!(watch.look(&waiting, |_| true).is_empty(), "it runs again");
        assert_eq!(watch.look(&waiting, |_| false), vec![TERMINAL], "and quit");
    }

    /// A program that is not running when the host starts is tried at once, and each program is
    /// judged by its own process.
    #[test]
    fn each_program_is_judged_by_its_own_process() {
        let mut watch = Watch::default();
        let ready = watch.look(&[TERMINAL, KONSOLE], |terminal| terminal == KONSOLE);
        assert_eq!(ready, vec![TERMINAL]);
        let ready = watch.look(&[TERMINAL, KONSOLE], |_| false);
        assert_eq!(
            ready,
            vec![KONSOLE],
            "the other quit, and the first is not tried again"
        );
    }

    /// A program with no change waiting is forgotten, so a change made later is tried at once.
    #[test]
    fn a_program_with_nothing_waiting_is_forgotten() {
        let mut watch = Watch::default();
        assert_eq!(watch.look(&[TERMINAL], |_| false), vec![TERMINAL]);
        assert!(watch.look(&[], |_| false).is_empty());
        assert_eq!(watch.look(&[TERMINAL], |_| false), vec![TERMINAL]);
    }

    /// A record that is not there names no change.
    #[test]
    fn a_record_that_is_not_there_names_no_change() {
        let directory = std::env::temp_dir().join(format!(
            "kr-watch-no-record-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        ));
        std::fs::create_dir_all(&directory).expect("a directory");
        let record = ProfileRecord::in_state_directory(&directory);
        assert!(waiting_changes(&record).is_empty());
        std::fs::remove_dir_all(&directory).expect("removed");
    }

    /// A run that failed is kept in the log with its exit status and both outputs, whatever it said
    /// on either.
    #[cfg(unix)]
    #[test]
    fn a_run_that_fails_is_logged_with_its_status_and_both_outputs() {
        use std::os::unix::process::ExitStatusExt as _;

        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: b"Terminal: nothing is waiting\n".to_vec(),
            stderr: b"the state folder could not be read\n".to_vec(),
        };
        let said = apply_said(&output);
        assert!(said.contains("exit status: 1"), "{said}");
        assert!(said.contains("Terminal: nothing is waiting"), "{said}");
        assert!(
            said.contains("the state folder could not be read"),
            "{said}"
        );
    }

    /// Where the host's roots are the person's own, a program that is ready has the command run
    /// for it, by `act_on`, the function the watch calls at each look: it finds the same roots by
    /// itself. The watch's loop is not run here.
    #[tokio::test]
    async fn the_command_is_run_in_the_persons_own_roots() {
        let own = HostPaths::defaults().expect("the default roots");
        let ran = std::cell::Cell::new(false);
        let said = act_on(&[TERMINAL], &own, async { ran.set(true) }).await;
        assert_eq!(said, None);
        assert!(ran.get(), "the command ran");
    }

    /// A look that found no program ready runs nothing, in the person's own roots too.
    #[tokio::test]
    async fn no_command_is_run_when_no_program_is_ready() {
        let own = HostPaths::defaults().expect("the default roots");
        let ran = std::cell::Cell::new(false);
        let said = act_on(&[], &own, async { ran.set(true) }).await;
        assert_eq!(said, None, "and nothing is said");
        assert!(!ran.get(), "nothing is run");
    }

    /// Where the host runs with a state folder of its own, a program that is ready has nothing run
    /// for it, by `act_on`, the function the watch calls at each look, and the reason is said.
    #[tokio::test]
    async fn the_command_is_not_run_where_the_host_has_roots_of_its_own() {
        let directory = std::env::temp_dir().join(format!(
            "kr-watch-own-roots-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        ));
        std::fs::create_dir_all(&directory).expect("a directory");
        let paths = HostPaths::new(directory.join("run"), directory.join("state")).expect("roots");
        let ran = std::cell::Cell::new(false);
        let said = act_on(&[TERMINAL], &paths, async { ran.set(true) }).await;
        assert!(!ran.get(), "nothing is run");
        assert_eq!(said, Some(NOT_OWN_ROOTS));
        assert!(NOT_OWN_ROOTS.contains("its own state folder"));
        std::fs::remove_dir_all(&directory).expect("removed");
    }
}
