//! The folder a root shell starts in on Windows, held open from the moment its place is checked
//! until the shell has ended.
//!
//! The system creates a process in a directory it is given by name, so the name is the one
//! weak point of a start. The worker opens the folder itself, reads the identity of it and of every
//! folder above it from that handle, and compares them with the identities the host placed the
//! session by. While the handle is held the folder cannot be renamed or removed, and neither can a
//! folder above it, so no other folder can take its place under the name the process is created
//! with.

use std::os::windows::io::AsHandle as _;
use std::path::{Path, PathBuf};

use kr_transfer::{ObjectIdentity, StartDirectory};

use super::directory;
use crate::error::{Result, WorkerError};

/// A start folder held open, with the identities it was read as.
pub(super) struct HeldStart {
    /// The handle. While it is held the folder and every folder above it keep their names.
    _folder: StartDirectory,
    /// The identities of the folder and of every folder above it, nearest first.
    chain: Vec<ObjectIdentity>,
    /// The drive form of the path the handle reports: the name the process is created in.
    path: PathBuf,
}

impl HeldStart {
    /// Opens the folder `named` names and holds it, reads the identity of it and of every folder
    /// above it from the handle, and compares them with `expected`.
    ///
    /// The chain is read from the handle, but not all of it by handle: the climb opens each folder
    /// above the start by the path of the folder below it and checks that the parent reports that
    /// same path, and the recheck opens the start by the name the process is given. The
    /// name the process is created in is read by the system once when it is created and again when
    /// the process opens its current directory. What a drive letter stands for can change in
    /// between, and no handle stops that. Nothing is created here: a start that is refused here is
    /// refused before any process exists.
    ///
    /// # Errors
    ///
    /// Returns the refusal, in the words of a folder that does not open, when it does not open;
    /// in the words of a place that changed, when the chain read from it is not `expected`; and
    /// in the words of a place that could not be read, when no chain can be read from it, when
    /// its volume is not one whose identities can be verified, when the handle reports no path,
    /// or when the drive form of that path can name another folder.
    pub(super) fn hold(named: &str, expected: &[ObjectIdentity]) -> Result<Self> {
        let folder = kr_transfer::open_start_directory(Path::new(named)).map_err(|error| {
            WorkerError::pty(
                "start the root shell",
                directory::why_it_does_not_open(error),
            )
        })?;
        let chain = read_chain(&folder).ok_or_else(unreadable)?;
        if chain != expected {
            return Err(changed());
        }
        let final_path = kr_transfer::final_path(folder.as_handle()).map_err(|_| unreadable())?;
        let path =
            kr_transfer::process_directory_in_drive_form(&final_path).ok_or_else(unreadable)?;
        Ok(Self {
            _folder: folder,
            chain,
            path,
        })
    }

    /// Returns the identities of the folder and of every folder above it that the start was
    /// held to, nearest first.
    pub(super) fn chain(&self) -> &[ObjectIdentity] {
        &self.chain
    }

    /// Returns the path the process is created in: the drive form of the path the held handle
    /// reports, which is the form the console's own programs read, and which `hold` took only
    /// because the system reads it as the same folder.
    pub(super) fn process_directory(&self) -> &Path {
        &self.path
    }

    /// Reads the folder again by the name the process is given and compares what it reads with
    /// what the start was held to. This is a second look and not the guarantee: it reads a name,
    /// and so shows a lasting substitution and nothing of what the system used to create the
    /// process.
    ///
    /// # Errors
    ///
    /// Returns the refusal, in the words of a place that changed, when the chain read is not the
    /// one held, and in the words of a place that could not be read, when none can be read.
    pub(super) fn is_still_there(&self) -> Result<()> {
        #[cfg(test)]
        let replaced = seam::replaced_recheck();
        #[cfg(not(test))]
        let replaced: Option<Vec<ObjectIdentity>> = None;
        let now = match replaced {
            Some(chain) => chain,
            None => {
                let folder = kr_transfer::open_start_directory(self.process_directory())
                    .map_err(|_| unreadable())?;
                read_chain(&folder).ok_or_else(unreadable)?
            }
        };
        if now == self.chain {
            Ok(())
        } else {
            Err(changed())
        }
    }
}

/// Reads the identities of the folder a handle holds and of every folder above it, from the
/// handle, and says nothing when the chain cannot be read or is on a volume whose identities
/// cannot be verified.
fn read_chain(folder: &StartDirectory) -> Option<Vec<ObjectIdentity>> {
    #[cfg(test)]
    if seam::reads_no_identity() {
        return None;
    }
    let copy = kr_transfer::dir_from_descriptor(folder).ok()?;
    let (identities, directories) = kr_transfer::identity_chain_from(copy).ok()?.into_parts();
    #[cfg(test)]
    let verifiable = seam::replaced_facts().map_or_else(
        || kr_transfer::start_can_be_verified(&directories),
        |facts| kr_transfer::chain_can_be_verified(&facts),
    );
    #[cfg(not(test))]
    let verifiable = kr_transfer::start_can_be_verified(&directories);
    verifiable.then_some(identities)
}

/// The refusal of a start whose folder is not the one the host placed the session by.
fn changed() -> WorkerError {
    WorkerError::pty("start the root shell", directory::CHANGED)
}

/// The refusal of a start whose folder's identity cannot be read or verified.
fn unreadable() -> WorkerError {
    WorkerError::pty("start the root shell", directory::UNREADABLE)
}

/// The replacements a test makes of what the start reads, so that a case reaches a branch no
/// volume of the machine it runs on can show.
#[cfg(test)]
pub(super) mod seam {
    use std::cell::{Cell, RefCell};

    use kr_transfer::{ObjectIdentity, VolumeFacts};

    thread_local! {
        /// The chain the recheck of the start folder reads instead of reading the folder.
        static RECHECK: RefCell<Option<Vec<ObjectIdentity>>> = const { RefCell::new(None) };
        /// Whether the read of the held folder's chain finds no identity.
        static NO_IDENTITY: Cell<bool> = const { Cell::new(false) };
        /// The facts of the volumes of the chain instead of the facts the handles give.
        static FACTS: RefCell<Option<Vec<VolumeFacts>>> = const { RefCell::new(None) };
        /// How many times the replacement facts were asked for.
        static FACTS_ASKED: Cell<usize> = const { Cell::new(0) };
        /// The directory the last start on this thread gave the process it created.
        static GIVEN: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
    }

    /// Puts every replacement back when it is dropped.
    pub(in crate::pty) struct Replaced;

    impl Drop for Replaced {
        fn drop(&mut self) {
            RECHECK.with(|chain| chain.borrow_mut().take());
            NO_IDENTITY.with(|no_identity| no_identity.set(false));
            FACTS.with(|facts| facts.borrow_mut().take());
            FACTS_ASKED.with(|asked| asked.set(0));
        }
    }

    /// Makes the recheck read `chain`.
    pub(in crate::pty) fn recheck_reads(chain: Vec<ObjectIdentity>) -> Replaced {
        RECHECK.with(|slot| *slot.borrow_mut() = Some(chain));
        Replaced
    }

    /// Makes the read of the held folder's chain find no identity.
    pub(in crate::pty) fn chain_read_finds_no_identity() -> Replaced {
        NO_IDENTITY.with(|no_identity| no_identity.set(true));
        Replaced
    }

    /// Makes the volumes of the chain read as `facts`.
    pub(in crate::pty) fn volumes_read_as(facts: Vec<VolumeFacts>) -> Replaced {
        FACTS.with(|slot| *slot.borrow_mut() = Some(facts));
        Replaced
    }

    /// Returns how many times the replacement facts were asked for.
    pub(in crate::pty) fn facts_asked() -> usize {
        FACTS_ASKED.with(Cell::get)
    }

    /// Notes the directory a start gives the process it creates.
    pub(in crate::pty) fn note_the_directory_given(directory: &std::path::Path) {
        GIVEN.with(|slot| *slot.borrow_mut() = Some(directory.to_path_buf()));
    }

    /// Returns the directory the last start on this thread gave its process, and forgets it.
    pub(in crate::pty) fn directory_given() -> Option<std::path::PathBuf> {
        GIVEN.with(|slot| slot.borrow_mut().take())
    }

    /// Returns the chain the recheck is to read, when a case replaced it.
    pub(super) fn replaced_recheck() -> Option<Vec<ObjectIdentity>> {
        RECHECK.with(|slot| slot.borrow().clone())
    }

    /// Returns whether the read of the held folder's chain is to find no identity.
    pub(super) fn reads_no_identity() -> bool {
        NO_IDENTITY.with(Cell::get)
    }

    /// Returns the facts the volumes are to read as, when a case replaced them, and counts the
    /// ask.
    pub(super) fn replaced_facts() -> Option<Vec<VolumeFacts>> {
        let facts = FACTS.with(|slot| slot.borrow().clone());
        if facts.is_some() {
            FACTS_ASKED.with(|asked| asked.set(asked.get() + 1));
        }
        facts
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::path::Path;
    use std::time::{Duration, Instant};

    use kr_protocol::session::Dimensions;
    use kr_transfer::{ObjectIdentity, VolumeFacts};

    use super::seam;
    use crate::error::{Result, WorkerError};
    use crate::pty::directory::{CHANGED, UNREADABLE};
    use crate::pty::{Pty, Room, RootShell, ShellCommand};
    use crate::windows::conpty::{CREATED, OutputWaiter, RESUMED, TERMINATED_UNSTARTED};

    /// The identities of `directory` and of every folder above it, nearest first, as the start
    /// reads them.
    fn chain_of(directory: &Path) -> Vec<ObjectIdentity> {
        let held = kr_transfer::open_start_directory(directory).expect("the folder opens");
        let copy = kr_transfer::dir_from_descriptor(&held).expect("a copy of the handle");
        kr_transfer::identity_chain_from(copy)
            .expect("the chain is read")
            .identities()
            .to_vec()
    }

    /// A command that runs `script` in `work`, to start in the place `expected` names, if any.
    fn command_in(
        work: &Path,
        script: &str,
        expected: Option<Vec<ObjectIdentity>>,
    ) -> ShellCommand {
        let mut command = crate::testing::posix_script(script);
        command.cwd = work.display().to_string();
        command.expected_start = expected;
        command
    }

    /// Forgets the process this thread last created, so that a case sees only its own.
    fn forget_the_process() {
        CREATED.with(|created| created.borrow_mut().take());
        RESUMED.with(|resumed| resumed.set(false));
        TERMINATED_UNSTARTED.with(|terminated| terminated.set(false));
        seam::directory_given();
    }

    /// Whether this thread has created a process since it last forgot one.
    fn a_process_was_created() -> bool {
        CREATED.with(|created| created.borrow().is_some())
    }

    /// Waits up to a minute for the process this thread created to end and says how that went:
    /// `Room::Ready` is the process handle's own signal that it ended, and no clock says it. The
    /// minute only ends a case whose process is still there, and that case ends the process by
    /// dropping the terminal.
    fn the_created_process_ends() -> Room {
        let (_, process) = CREATED
            .with(|created| created.borrow_mut().take())
            .expect("the start created a process");
        OutputWaiter::over(process).wait(Duration::from_secs(60))
    }

    /// Waits up to a minute for the process this thread created to end and, only when it has,
    /// collects the shell's status. Says whether it ended and its status was collected.
    fn ended_and_collected(shell: &mut RootShell) -> bool {
        the_created_process_ends() == Room::Ready && shell.wait().is_ok()
    }

    /// What came of starting a command in a terminal of its own.
    struct Attempt {
        /// The root shell, or the refusal.
        outcome: Result<RootShell>,
        /// How many times the admission was asked.
        asked: usize,
        /// Whether a process was created.
        process_created: bool,
        /// The directory the start gave the process it created, when it got that far.
        directory_given: Option<std::path::PathBuf>,
        /// The terminal: a shell started in it ends when it goes.
        pty: Pty,
    }

    impl Attempt {
        /// The words of the refusal, when the start was refused as a failure to start the shell.
        fn refusal(&self) -> Option<String> {
            match &self.outcome {
                Err(refused @ WorkerError::Pty { .. }) => Some(refused.to_string()),
                _ => None,
            }
        }
    }

    /// Starts `command` in a terminal of its own and says what came of it.
    fn launch(command: &ShellCommand) -> Attempt {
        forget_the_process();
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let asked = std::cell::Cell::new(0_usize);
        let outcome = pty.launch(command, |_| {
            asked.set(asked.get() + 1);
            Ok(())
        });
        Attempt {
            outcome,
            asked: asked.get(),
            process_created: a_process_was_created(),
            directory_given: seam::directory_given(),
            pty,
        }
    }

    /// Reads the terminal's output until `marker` has appeared in it, or it has ended, or twenty
    /// seconds have passed.
    fn read_until(pty: &Pty, marker: &str) -> String {
        let mut reader = pty.reader().expect("a reader");
        let waiter = pty.output_waiter();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = String::new();
        let mut buffer = [0_u8; 256];
        while Instant::now() < deadline && !seen.contains(marker) {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => seen.push_str(&String::from_utf8_lossy(&buffer[..read])),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    match waiter
                        .as_ref()
                        .map(|waiter| waiter.wait(Duration::from_millis(50)))
                    {
                        Some(Room::Gone) => break,
                        Some(_) => {}
                        None => std::thread::yield_now(),
                    }
                }
                Err(_) => break,
            }
        }
        seen
    }

    /// A volume that is local NTFS, for one folder of a chain.
    fn local_ntfs(file_index: u64) -> VolumeFacts {
        VolumeFacts {
            file_system: "NTFS".to_owned(),
            remote: false,
            serial: 7,
            file_index,
        }
    }

    /// Chains that each differ from `expected` in one way: in the first identity; in an
    /// ancestor's identity, with the first unchanged; shorter by a folder; and longer by one.
    fn chains_that_differ_from(
        expected: &[ObjectIdentity],
    ) -> Vec<(&'static str, Vec<ObjectIdentity>)> {
        assert!(expected.len() >= 3, "a folder with ancestors: {expected:?}");
        let mut first = expected.to_vec();
        first[0].file_id = first[0].file_id.wrapping_add(1);
        let mut ancestor = expected.to_vec();
        ancestor[1].file_id = ancestor[1].file_id.wrapping_add(1);
        let mut shorter = expected.to_vec();
        shorter.pop();
        let mut longer = expected.to_vec();
        longer.push(expected[expected.len() - 1]);
        vec![
            ("the first identity differs", first),
            ("an ancestor's identity differs", ancestor),
            ("the chain is a folder shorter", shorter),
            ("the chain is a folder longer", longer),
        ]
    }

    /// A start in the place the host expected, with nothing replaced, starts and runs: the control
    /// of the cases that follow.
    #[test]
    fn a_start_in_the_expected_place_starts_when_nothing_is_replaced() {
        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let command = command_in(&work, ": > ran-here", Some(chain_of(&work)));
        let started = launch(&command);
        let Ok(mut shell) = started.outcome else {
            panic!("the start is refused: {:?}", started.outcome);
        };
        assert!(
            ended_and_collected(&mut shell),
            "the shell ends within a minute and its status is collected"
        );
        assert!(
            work.join("ran-here").exists(),
            "the shell ran in the folder"
        );
    }

    /// A recheck that finds the folder is not the one it was opened as ends the process it
    /// created before it runs, whichever way the chain it reads differs from the one held: the
    /// process existed and had not been resumed, the start ended it by its own call, and nothing
    /// it would have done is done.
    #[test]
    fn a_recheck_that_reads_another_place_ends_the_process_before_it_runs() {
        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let expected = chain_of(&work);
        let command = command_in(&work, ": > ran-here", Some(expected.clone()));
        for (what, other) in chains_that_differ_from(&expected) {
            let _replaced = seam::recheck_reads(other);
            let started = launch(&command);
            let refusal = started.refusal();
            assert!(
                refusal
                    .as_deref()
                    .is_some_and(|words| words.contains(CHANGED)),
                "{what}: the start is refused as a place that changed: {refusal:?}"
            );
            assert!(
                started.process_created,
                "{what}: the process existed when the start was refused"
            );
            assert!(
                !RESUMED.with(std::cell::Cell::get),
                "{what}: the process had been resumed when the start was refused"
            );
            assert!(
                TERMINATED_UNSTARTED.with(std::cell::Cell::get),
                "{what}: the start ended the process it had not started"
            );
            assert_eq!(
                the_created_process_ends(),
                Room::Ready,
                "{what}: the refused start's process is still there"
            );
            assert!(
                !work.join("ran-here").exists(),
                "{what}: the shell ran, though its start was refused"
            );
        }
    }

    /// A start that is to be held to a place and whose place has no identity is refused before the
    /// admission is asked and before a process exists; a start with nothing to be held to starts.
    #[test]
    fn a_start_whose_place_has_no_identity_is_refused_before_a_process_exists() {
        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let _replaced = seam::chain_read_finds_no_identity();

        let held_to = command_in(&work, ": > ran-here", Some(chain_of(&work)));
        let refused = launch(&held_to);
        let refusal = refused.refusal();
        assert!(
            refusal
                .as_deref()
                .is_some_and(|words| words.contains(UNREADABLE)),
            "a place was expected: the start is refused as a place that could not be read: {refusal:?}"
        );
        assert_eq!(refused.asked, 0, "the admission was not asked");
        assert!(!refused.process_created, "no process was to be created");

        let free = command_in(&work, ": > ran-here", None);
        let started = launch(&free);
        let Ok(mut shell) = started.outcome else {
            panic!(
                "a start with no place to be held to is refused: {:?}",
                started.outcome
            );
        };
        assert!(
            ended_and_collected(&mut shell),
            "the shell ends within a minute and its status is collected"
        );
        assert!(
            work.join("ran-here").exists(),
            "the shell ran in the folder"
        );
    }

    /// A folder whose volume cannot be verified is started in by the name the request gave, and
    /// nothing is read of it: the process is given that spelling, which a case can tell from the
    /// folder's plain name; where a place was expected, it is a folder with no identity and the
    /// start is refused.
    #[test]
    fn a_start_that_cannot_be_verified_keeps_the_requests_name_and_is_refused_when_a_place_was_expected()
     {
        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let remote = VolumeFacts {
            remote: true,
            ..local_ntfs(1)
        };
        let _replaced = seam::volumes_read_as(vec![remote.clone(), remote]);

        let mut free = command_in(&work, ": > ran-here", None);
        // A spelling of the folder that is not its plain name, and that a rewrite would change.
        free.cwd = format!("{}\\.", work.display());
        let started = launch(&free);
        let Ok(mut shell) = started.outcome else {
            panic!(
                "a start that is held to nothing is refused: {:?}",
                started.outcome
            );
        };
        assert_eq!(shell.start_chain(), None, "nothing was read of the folder");
        assert_eq!(
            started
                .directory_given
                .as_ref()
                .map(|given| given.display().to_string()),
            Some(free.cwd.clone()),
            "the process was given the spelling the request used"
        );
        assert!(
            ended_and_collected(&mut shell),
            "the shell ends within a minute and its status is collected"
        );
        assert!(
            work.join("ran-here").exists(),
            "the shell ran in the folder"
        );
        assert_eq!(
            seam::facts_asked(),
            0,
            "the volume was not asked about, for a start that is held to nothing"
        );

        let held_to = command_in(&work, ": > ran-too", Some(chain_of(&work)));
        let refused = launch(&held_to);
        let refusal = refused.refusal();
        assert!(
            refusal
                .as_deref()
                .is_some_and(|words| words.contains(UNREADABLE)),
            "a place was expected: the start is refused as a place that could not be read: {refusal:?}"
        );
        assert_eq!(refused.asked, 0, "the admission was not asked");
        assert!(!refused.process_created, "no process was to be created");
        assert_eq!(
            seam::facts_asked(),
            1,
            "the volume was asked about once, for a start that is held to a place"
        );
    }

    /// An expectation that differs from the chain of the folder the worker holds, whichever way it
    /// differs, is refused before the admission is asked and before a process exists; an equal one
    /// starts, and the chain it started in is reported.
    #[test]
    fn a_chain_that_differs_from_the_expected_one_is_refused_before_a_process_exists() {
        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let expected = chain_of(&work);

        for (what, other) in chains_that_differ_from(&expected) {
            let differing = command_in(&work, ": > ran-here", Some(other));
            let refused = launch(&differing);
            let refusal = refused.refusal();
            assert!(
                refusal
                    .as_deref()
                    .is_some_and(|words| words.contains(CHANGED)),
                "{what}: the start is refused as a place that changed: {refusal:?}"
            );
            assert_eq!(refused.asked, 0, "{what}: the admission was not asked");
            assert!(
                !refused.process_created,
                "{what}: no process was to be created"
            );
            assert!(
                !work.join("ran-here").exists(),
                "{what}: the shell ran, though its start was refused"
            );
        }

        let equal = command_in(&work, ": > ran-here", Some(expected.clone()));
        let started = launch(&equal);
        let Ok(mut shell) = started.outcome else {
            panic!("an equal chain is refused: {:?}", started.outcome);
        };
        assert_eq!(
            shell.start_chain(),
            Some(expected.as_slice()),
            "the chain the shell started in is reported"
        );
        assert!(
            ended_and_collected(&mut shell),
            "the shell ends within a minute and its status is collected"
        );
        assert!(
            work.join("ran-here").exists(),
            "the shell ran in the folder"
        );
    }

    /// What a start folder showed of being held, as seen by the case that started the shell.
    struct HeldFolder {
        /// What the shell wrote before it waited.
        seen: String,
        /// The result of renaming the folder while the shell lived.
        renamed_while_it_lives: std::io::Result<()>,
        /// Whether the folder was still where it was after that rename.
        still_in_place: bool,
        /// Whether the shell's process ended within a minute of being told to.
        ended: bool,
        /// Whether `collect` collected the shell's status.
        collected: bool,
        /// The result of renaming the folder once the status was collected.
        renamed_after: std::io::Result<()>,
    }

    /// Starts a shell that leaves the folder it was started in and waits, tries to rename the
    /// folder while the shell lives, lets the shell end, has `collect` collect its status, and
    /// tries to rename the folder then, while the root shell is still held.
    fn the_folder_is_held_until_the_status_is_collected(
        collect: impl FnOnce(&mut RootShell) -> bool,
    ) -> HeldFolder {
        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        let away = host.root().join("work-away");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let command = command_in(
            &work,
            "cd ..; printf 'kr-%s\\n' left; read line",
            Some(chain_of(&work)),
        );
        let started = launch(&command);
        let Ok(mut shell) = started.outcome else {
            panic!("the start is refused: {:?}", started.outcome);
        };
        let seen = read_until(&started.pty, "kr-left");
        let renamed_while_it_lives = std::fs::rename(&work, &away);
        let still_in_place = work.is_dir() && !away.exists();
        started
            .pty
            .writer()
            .expect("a writer")
            .write_all(b"\n")
            .expect("the line is written");
        let ended = the_created_process_ends() == Room::Ready;
        let collected = ended && collect(&mut shell);
        let renamed_after = if collected {
            std::fs::rename(&work, &away)
        } else {
            Err(std::io::Error::other("the status was not collected"))
        };
        HeldFolder {
            seen,
            renamed_while_it_lives,
            still_in_place,
            ended,
            collected,
            renamed_after,
        }
    }

    /// The folder is held while the root shell lives, also after the shell has left it, and is
    /// released when `try_wait` returns the shell's status, while the root shell still exists.
    #[test]
    fn the_start_folder_is_held_until_try_wait_collects_the_root_shell() {
        let held = the_folder_is_held_until_the_status_is_collected(|shell| {
            matches!(shell.try_wait(), Ok(Some(_)))
        });
        assert!(
            held.seen.contains("kr-left"),
            "the shell left the folder: {:?}",
            held.seen
        );
        assert!(
            held.renamed_while_it_lives.is_err(),
            "the folder the shell started in was renamed while the shell lives, though it left it"
        );
        assert!(held.still_in_place, "the folder moved");
        assert!(held.ended, "the shell's process ended within a minute");
        assert!(held.collected, "try_wait returned the shell's status");
        assert!(
            held.renamed_after.is_ok(),
            "the folder can be renamed once the shell's status is collected: {:?}",
            held.renamed_after
        );
    }

    /// The folder is held while the root shell lives, also after the shell has left it, and is
    /// released when `wait` returns the shell's status, while the root shell still exists.
    #[test]
    fn the_start_folder_is_held_until_wait_collects_the_root_shell() {
        let held = the_folder_is_held_until_the_status_is_collected(|shell| shell.wait().is_ok());
        assert!(
            held.seen.contains("kr-left"),
            "the shell left the folder: {:?}",
            held.seen
        );
        assert!(
            held.renamed_while_it_lives.is_err(),
            "the folder the shell started in was renamed while the shell lives, though it left it"
        );
        assert!(held.still_in_place, "the folder moved");
        assert!(held.ended, "the shell's process ended within a minute");
        assert!(held.collected, "wait returned the shell's status");
        assert!(
            held.renamed_after.is_ok(),
            "the folder can be renamed once the shell's status is collected: {:?}",
            held.renamed_after
        );
    }
}
