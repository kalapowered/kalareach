//! Writing the record of what a session owns, off the session's lock; the wait of the request that
//! makes room for a program is the one exception.
//!
//! The record changes as the session runs, on the cadence [`crate::lifecycle`] describes, and the
//! session is locked while it is observed. A write waits for the disk, and the lock is the one
//! input acceptance and the terminal's reader take, so the write is handed to a thread of its own
//! that holds a connection beside the journal's. Only the latest record matters: a record that
//! has been replaced before it was written is dropped.
//!
//! A record that could not be written is tried again by the thread, a second after each refused
//! attempt, until the journal takes it or a newer record replaces it. The record is what a crash's
//! cleanup acts on, and an idle session is observed only on the sweep, so waiting for the next
//! observation would leave a stall of the journal's a sweep long in what the cleanup knows. A
//! record that could not be written is also sent again at the next observation, changed or not.
//!
//! The thread never creates the journal. It opens the file the session made, late and by its path,
//! so a journal that was moved or lost before the first open is not replaced: the write is refused
//! as a loss, which the session is told, and no file is left at the old path.
//!
//! A journal that is gone is also what the session says about its durability: the thread notes it
//! in the session's journal health, as the session does for a write of its own that failed, so the
//! answer stops claiming records that are not kept. A journal that is there and busy is only a
//! refusal to try again: its file is where the session made it, and nothing is lost. The health
//! clears the way the session clears any failure, once the journal answers again.
//!
//! A record can be handed over with a request to be told whether it was written
//! ([`OwnedWriter::submit_acknowledged`]): a caller that must not go on until the record is on
//! disk waits for the answer, and a caller that starts a server does so outside the session's
//! lock. The request that makes room for a program waits inside it, for a bound: the program is
//! made under the same lock, so no closure comes between the write and the start.
//!
//! The thread ends when the writer is dropped.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;

use kr_protocol::ids::SessionId;

use crate::error::WorkerError;
use crate::journal::LaunchFile;
use crate::ownership::OwnedRecord;
use crate::persistence::fault::JournalHealth;

/// How long a write waits for a lock another connection to the journal holds.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the thread waits before it tries again a record the journal refused.
const RETRY: Duration = Duration::from_secs(1);

/// Opens the journal that is at `path`, for reading and writing, and creates nothing.
///
/// The thread opens late, and a journal that was moved or lost before then must stay lost: an open
/// that creates would put a new empty database at the old path and hide the loss. An open of a
/// journal that is not there fails, because `SQLITE_OPEN_CREATE` is not among the flags, the same
/// as for [`crate::journal::Journal::open_existing`].
fn open_existing(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    kr_flush::release::open_connection(
        path,
        Some(
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ),
    )
}

/// Says whether `path` still names the journal the session made.
///
/// A session that launched has the file's identity, and the path must still name that file. The
/// answer is no when the path cannot be looked at (the file is gone, or the system refuses the
/// look), when what stands there is not a regular file, when its identity cannot be read, and when
/// it is another file. A journal that was not made for a launch has no identity to hold the path
/// to, and the answer is no only when nothing is there. A refusal that passes this has a journal
/// in its place, a busy or locked one, or one that cannot be opened, and the caller tries again.
fn names_the_journal(path: &Path, file: Option<&LaunchFile>) -> Result<(), WorkerError> {
    if let Some(file) = file {
        return file.check();
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(WorkerError::JournalUnavailable {
                detail: error.to_string(),
            })
        }
        _ => Ok(()),
    }
}

/// Why one attempt to write the record failed.
enum Unwritten {
    /// The path no longer names the journal the session made. The record is not kept anywhere the
    /// session can read it, and the session's durability says so.
    Lost(WorkerError),
    /// The journal refused, or could not be opened though it is there: a lock another connection
    /// holds is one of these. The record is tried again, and nothing is said about durability.
    Refused,
}

/// A writer of one session's [`OwnedRecord`].
#[derive(Debug)]
pub struct OwnedWriter {
    session_id: SessionId,
    #[cfg(feature = "testing")]
    thread: std::thread::JoinHandle<()>,
    sender: Sender<(OwnedRecord, Option<oneshot::Sender<bool>>)>,
    /// The record last handed to the thread, so an unchanged one is not sent again.
    sent: Mutex<Option<OwnedRecord>>,
    /// Whether the thread's last write failed.
    failed: Arc<AtomicBool>,
    /// Whether every write is to fail, for this host's own tests.
    #[cfg(feature = "testing")]
    writes_refused: Arc<AtomicBool>,
    /// The hold the next write waits at, for this host's own tests.
    #[cfg(feature = "testing")]
    held: Arc<Mutex<Option<WriteHold>>>,
}

/// What the thread does when a write is held: says it has arrived, then waits to be let go.
#[cfg(feature = "testing")]
type WriteHold = (oneshot::Sender<()>, oneshot::Receiver<()>);

impl OwnedWriter {
    /// Starts a writer for the journal at `path`.
    ///
    /// `file` is the file the session made for that journal, when it has one to name: the thread
    /// opens the path only while it still names that file. `health` is the session's journal
    /// health, where the thread notes that the journal is gone.
    ///
    /// # Errors
    ///
    /// Returns the operating system's failure when the thread cannot be started.
    pub fn start(
        path: PathBuf,
        session_id: SessionId,
        file: Option<LaunchFile>,
        health: Arc<JournalHealth>,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = channel::<(OwnedRecord, Option<oneshot::Sender<bool>>)>();
        let failed = Arc::new(AtomicBool::new(false));
        let outcome = Arc::clone(&failed);
        #[cfg(feature = "testing")]
        let writes_refused = Arc::new(AtomicBool::new(false));
        #[cfg(feature = "testing")]
        let refusing = Arc::clone(&writes_refused);
        #[cfg(feature = "testing")]
        let held: Arc<Mutex<Option<WriteHold>>> = Arc::new(Mutex::new(None));
        #[cfg(feature = "testing")]
        let holding = Arc::clone(&held);
        let thread = std::thread::Builder::new()
            .name("kr-owned-record".to_owned())
            .spawn(move || {
                let mut connection: Option<rusqlite::Connection> = None;
                // The record the journal refused, until it takes it or a newer one comes.
                let mut refused: Option<OwnedRecord> = None;
                loop {
                    // The callers that asked to be told what became of the record they handed over.
                    let mut acknowledge: Vec<oneshot::Sender<bool>> = Vec::new();
                    let mut record = match refused.take() {
                        Some(refused) => match receiver.recv_timeout(RETRY) {
                            Ok((newer, asked)) => {
                                acknowledge.extend(asked);
                                newer
                            }
                            Err(RecvTimeoutError::Timeout) => refused,
                            Err(RecvTimeoutError::Disconnected) => return,
                        },
                        None => match receiver.recv() {
                            Ok((record, asked)) => {
                                acknowledge.extend(asked);
                                record
                            }
                            Err(_) => return,
                        },
                    };
                    // Only the latest matters, and every caller that asked to be told is told
                    // what became of it.
                    while let Ok((newer, asked)) = receiver.try_recv() {
                        record = newer;
                        acknowledge.extend(asked);
                    }
                    #[cfg(feature = "testing")]
                    {
                        let hold = holding
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take();
                        if let Some((arrived, go)) = hold {
                            let _ = arrived.send(());
                            let _ = go.blocking_recv();
                        }
                    }
                    let written = (|| -> Result<(), Unwritten> {
                        #[cfg(feature = "testing")]
                        if refusing.load(Ordering::Acquire) {
                            return Err(Unwritten::Refused);
                        }
                        if connection.is_none() {
                            // The path must name the journal the session made both before the open
                            // and after it, so a file put there in between is not one the record
                            // goes into.
                            names_the_journal(&path, file.as_ref()).map_err(Unwritten::Lost)?;
                            let opened = open_existing(&path).map_err(|_| Unwritten::Refused)?;
                            names_the_journal(&path, file.as_ref()).map_err(Unwritten::Lost)?;
                            opened
                                .busy_timeout(BUSY_TIMEOUT)
                                .map_err(|_| Unwritten::Refused)?;
                            opened
                                .pragma_update(None, "synchronous", "FULL")
                                .map_err(|_| Unwritten::Refused)?;
                            connection = Some(opened);
                        }
                        let connection = connection.as_ref().expect("opened above");
                        crate::journal::write_owned(connection, session_id, &record)
                            .map_err(|_| Unwritten::Refused)
                    })();
                    // A refusal with the journal gone is a loss whatever it was refused for: an
                    // open that found nothing at the path is refused for want of a file.
                    let written = match written {
                        Err(Unwritten::Refused) => match names_the_journal(&path, file.as_ref()) {
                            Err(lost) => Err(Unwritten::Lost(lost)),
                            Ok(()) => Err(Unwritten::Refused),
                        },
                        other => other,
                    };
                    // Said before any caller is answered, so an answer of `false` that follows
                    // finds the session's durability already saying the record is not kept.
                    if let Err(Unwritten::Lost(lost)) = &written {
                        health.note_write_failed(lost.to_string());
                    }
                    if written.is_err() {
                        connection = None;
                        refused = Some(record);
                    }
                    outcome.store(written.is_err(), Ordering::Release);
                    for asked in acknowledge {
                        let _ = asked.send(written.is_ok());
                    }
                }
            })?;
        #[cfg(not(feature = "testing"))]
        drop(thread);
        Ok(Self {
            session_id,
            #[cfg(feature = "testing")]
            thread,
            sender,
            sent: Mutex::new(None),
            failed,
            #[cfg(feature = "testing")]
            writes_refused,
            #[cfg(feature = "testing")]
            held,
        })
    }

    /// Disconnect the sender and wait for the last queued write and the journal connection to end.
    /// Call outside the session lock on the thread that owns the test worker.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn finish_for_tests(self) -> bool {
        drop(self.sender);
        self.thread.join().is_ok() && !self.failed.load(Ordering::Acquire)
    }

    /// Makes every write from now on fail, for this host's own tests. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    pub fn refuse_writes(&self) {
        self.writes_refused.store(true, Ordering::Release);
    }

    /// Holds the next write at the moment the thread has the record it is to write and has not
    /// written it, for this host's own tests: an older record is then in flight while the case
    /// asks for another write.
    ///
    /// Returns the end that says the thread has arrived there and the end that lets it go on;
    /// dropping that end lets it go on too. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn hold_next_write(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrived, watch) = oneshot::channel();
        let (release, go) = oneshot::channel();
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Hands the thread `record`, unless it is the one last handed and that was written.
    pub fn submit(&self, record: OwnedRecord) {
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        if sent.as_ref() == Some(&record) && !self.failed.load(Ordering::Acquire) {
            return;
        }
        if self.sender.send((record.clone(), None)).is_ok() {
            *sent = Some(record);
        }
    }

    /// Whether the thread's last attempt to write failed, for the host's own tests. It compiles to
    /// nothing without the `testing` feature.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn last_write_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// Hands the thread `record` and returns what says whether it was written.
    ///
    /// The record is sent whether or not it is the one last handed: a caller that waits for the
    /// answer needs a write that happened after it asked. `true` means that this record, or a
    /// later one that replaced it in the queue before it was written, is on disk; a later record
    /// of the same session names everything this one does that still runs. The answer is `false`
    /// when the write failed: the thread then tries the record again, but the answer is not given
    /// twice. The receiver is dropped unanswered only if the thread has ended, which the caller
    /// reads as a record that was not written.
    #[must_use]
    pub fn submit_acknowledged(&self, record: OwnedRecord) -> oneshot::Receiver<bool> {
        let (answer, receiver) = oneshot::channel();
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        if self.sender.send((record.clone(), Some(answer))).is_ok() {
            *sent = Some(record);
        }
        receiver
    }

    /// Returns the session this writer writes for.
    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;
    use crate::journal::Journal;
    use crate::persistence::fault::FaultKind;
    use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};

    fn record(pid: u64) -> OwnedRecord {
        let root = ProcessStartIdentity::new(pid, ProcessStartSource::MacosProcBsdInfo, pid * 3);
        OwnedRecord {
            boot: None,
            processes: vec![root.clone()],
            root,
            cgroup: None,
            boundary: "terminal process group".into(),
            limits: Vec::new(),
            backends: Vec::new(),
        }
    }

    /// What the thread answers to the record of `pid`, handed over with a request to be told. The
    /// wait has a bound, so a thread that never answers fails a case and does not hold it.
    async fn answered(writer: &OwnedWriter, pid: u64) -> bool {
        tokio::time::timeout(
            Duration::from_secs(60),
            writer.submit_acknowledged(record(pid)),
        )
        .await
        .expect("an answer comes")
        .expect("the thread answers")
    }

    fn failure_kind(health: &JournalHealth) -> Option<FaultKind> {
        health.condition().fault().map(|fault| fault.kind)
    }

    fn failure_words(health: &JournalHealth) -> Option<String> {
        health.condition().fault().map(|fault| fault.detail.clone())
    }

    #[tokio::test]
    async fn shutdown_waits_for_the_last_queued_record() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let path = temp.path().join("journal.sqlite");
        let session = SessionId::new(kr_ipc::new_uuid());
        let journal = Journal::open(&path).unwrap();
        let writer = OwnedWriter::start(path, session, None, Arc::clone(journal.health())).unwrap();
        let (held, release) = writer.hold_next_write();
        writer.submit(record(1));
        tokio::time::timeout(Duration::from_secs(60), held)
            .await
            .unwrap()
            .unwrap();
        writer.submit(record(2));
        let finishing = std::thread::spawn(move || writer.finish_for_tests());
        assert!(!finishing.is_finished());
        release.send(()).unwrap();
        assert!(finishing.join().unwrap());
        assert_eq!(journal.read_owned(session).unwrap(), Some(record(2)));
    }

    #[tokio::test]
    async fn a_journal_moved_before_the_first_open_is_not_replaced() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let path = temp.path().join("journal.sqlite");
        let moved = temp.path().join("journal.moved");
        let session = SessionId::new(kr_ipc::new_uuid());
        drop(Journal::open(&path).unwrap());
        std::fs::rename(&path, &moved).unwrap();
        let health = JournalHealth::shared();
        // The thread opens when it has a record to write, so it has opened nothing yet.
        let writer = OwnedWriter::start(path.clone(), session, None, Arc::clone(&health)).unwrap();
        assert!(
            !answered(&writer, 1).await,
            "a journal that is not there took the record"
        );
        assert!(writer.last_write_failed());
        assert!(
            !path.exists(),
            "the thread made a new journal where the lost one stood"
        );
        assert!(
            !health.is_healthy(),
            "the session's durability still says its records are kept"
        );
        assert_eq!(failure_kind(&health), Some(FaultKind::WriteFailed));
        assert!(
            failure_words(&health)
                .is_some_and(|words| words.starts_with("the session journal is unavailable")),
            "the loss is not said in the words of a journal failure"
        );

        // The journal that comes back is the one written to, at the thread's next try.
        std::fs::rename(&moved, &path).unwrap();
        assert!(
            answered(&writer, 2).await,
            "the journal that came back refused the record"
        );
        assert!(writer.finish_for_tests());
        assert_eq!(
            Journal::open(&path).unwrap().read_owned(session).unwrap(),
            Some(record(2))
        );
    }

    // A case that moves a journal while the session's own connection holds it cannot run where a
    // file in use cannot be renamed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_moved_journal_turns_the_durability_answer_and_the_journal_back_clears_it() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let path = temp.path().join("journal.sqlite");
        let moved = temp.path().join("journal.moved");
        let session = SessionId::new(kr_ipc::new_uuid());
        let mut journal = Journal::for_launch(Some(path.as_path()), 0, None).unwrap();
        let health = Arc::clone(journal.health());
        let file = journal.launch_file();
        assert!(file.is_some(), "a journal made for a launch names its file");
        let writer = OwnedWriter::start(path.clone(), session, file, Arc::clone(&health)).unwrap();
        assert!(health.is_healthy());

        // The journal goes, with the session's own connection still on it. The thread opens when
        // it has a record to write, so it has opened nothing yet.
        std::fs::rename(&path, &moved).unwrap();
        assert!(
            !answered(&writer, 1).await,
            "a journal that is not there took the record"
        );
        assert!(
            !health.is_healthy(),
            "the session's durability still says its records are kept"
        );
        assert_eq!(failure_kind(&health), Some(FaultKind::WriteFailed));
        assert!(
            failure_words(&health)
                .is_some_and(|words| words.starts_with("the session journal is unavailable")),
            "the loss is not said in the words of a journal failure"
        );
        assert!(
            !path.exists(),
            "a new journal stands where the lost one did"
        );
        // That connection still answers, and it must not clear what it cannot see is lost.
        assert!(journal.recover(kr_ipc::now_ms()).is_err());
        assert!(!health.is_healthy(), "a journal that is gone was cleared");

        // The journal comes back, and the session clears the fault as it clears any other.
        std::fs::rename(&moved, &path).unwrap();
        assert!(
            answered(&writer, 2).await,
            "the journal that came back refused the record"
        );
        assert!(journal.recover(kr_ipc::now_ms()).unwrap().is_some());
        assert!(health.is_healthy(), "the journal is back and still faulted");
        assert!(writer.finish_for_tests());
        assert_eq!(journal.read_owned(session).unwrap(), Some(record(2)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_journal_replaced_by_another_file_is_lost_and_not_written_to() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let path = temp.path().join("journal.sqlite");
        let moved = temp.path().join("journal.moved");
        let session = SessionId::new(kr_ipc::new_uuid());
        let journal = Journal::for_launch(Some(path.as_path()), 0, None).unwrap();
        let health = Arc::clone(journal.health());
        // The journal's own files all go, the `-wal` and `-shm` with the main file, so the journal
        // that takes the path meets nothing of the first one's.
        for suffix in ["", "-wal", "-shm"] {
            let source = PathBuf::from(format!("{}{suffix}", path.display()));
            if source.exists() {
                std::fs::rename(&source, format!("{}{suffix}", moved.display())).unwrap();
            }
        }
        // A journal that is not the session's stands at its path.
        let other = Journal::open(&path).unwrap();
        let writer =
            OwnedWriter::start(path, session, journal.launch_file(), Arc::clone(&health)).unwrap();
        assert!(
            !answered(&writer, 1).await,
            "a journal that is not the session's took the record"
        );
        assert!(
            !health.is_healthy(),
            "the session's durability still says its records are kept"
        );
        assert_eq!(other.read_owned(session).unwrap(), None);
        assert!(!writer.finish_for_tests());
    }

    #[tokio::test]
    async fn a_busy_journal_is_tried_again_and_is_not_a_loss() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let path = temp.path().join("journal.sqlite");
        let session = SessionId::new(kr_ipc::new_uuid());
        let journal = Journal::for_launch(Some(path.as_path()), 0, None).unwrap();
        let health = Arc::clone(journal.health());
        let writer = OwnedWriter::start(
            path.clone(),
            session,
            journal.launch_file(),
            Arc::clone(&health),
        )
        .unwrap();
        let holder = rusqlite::Connection::open(&path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(
            !answered(&writer, 1).await,
            "a write the journal's lock prevented was reported as made"
        );
        assert!(writer.last_write_failed());
        assert!(
            health.is_healthy(),
            "a journal that is busy was reported as lost"
        );

        // The thread tries the record again, and the journal takes it.
        holder.execute_batch("ROLLBACK").unwrap();
        let released = std::time::Instant::now();
        while journal.read_owned(session).unwrap() != Some(record(1)) {
            assert!(
                released.elapsed() < Duration::from_secs(60),
                "the record the journal refused was not written once it answered"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(health.is_healthy());
        assert!(writer.finish_for_tests());
    }

    #[test]
    fn shutdown_reports_a_refused_final_write() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let session = SessionId::new(kr_ipc::new_uuid());
        let writer = OwnedWriter::start(
            temp.path().join("journal.sqlite"),
            session,
            None,
            JournalHealth::shared(),
        )
        .unwrap();
        writer.refuse_writes();
        writer.submit(record(1));
        assert!(!writer.finish_for_tests());
    }
}
