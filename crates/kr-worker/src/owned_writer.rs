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
//! so a journal that was moved or lost before the first open is a refused write, reported like any
//! other, and no file is left at the old path.
//!
//! A record can be handed over with a request to be told whether it was written
//! ([`OwnedWriter::submit_acknowledged`]): a caller that must not go on until the record is on
//! disk waits for the answer, and a caller that starts a server does so outside the session's
//! lock. The request that makes room for a program waits inside it, for a bound: the program is
//! made under the same lock, so no closure comes between the write and the start.
//!
//! The thread ends when the writer is dropped.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;

use kr_protocol::ids::SessionId;

use crate::ownership::OwnedRecord;

/// How long a write waits for a lock another connection to the journal holds.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the thread waits before it tries again a record the journal refused.
const RETRY: Duration = Duration::from_secs(1);

/// Opens the journal that is at `path`, for reading and writing, and creates nothing.
///
/// The thread opens late, and a journal that was moved or lost before then must stay lost: an open
/// that creates would put a new empty database at the old path and hide the loss. A journal that
/// is not there is a refused write like any other, and `SQLITE_OPEN_CREATE` is not among the
/// flags, the same as for [`crate::journal::Journal::open_existing`].
fn open_existing(path: &std::path::Path) -> rusqlite::Result<rusqlite::Connection> {
    kr_flush::release::open_connection(
        path,
        Some(
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ),
    )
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
    /// # Errors
    ///
    /// Returns the operating system's failure when the thread cannot be started.
    pub fn start(path: PathBuf, session_id: SessionId) -> std::io::Result<Self> {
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
                    let written = (|| -> rusqlite::Result<()> {
                        #[cfg(feature = "testing")]
                        if refusing.load(Ordering::Acquire) {
                            return Err(rusqlite::Error::InvalidQuery);
                        }
                        if connection.is_none() {
                            let opened = open_existing(&path)?;
                            opened.busy_timeout(BUSY_TIMEOUT)?;
                            opened.pragma_update(None, "synchronous", "FULL")?;
                            connection = Some(opened);
                        }
                        let connection = connection.as_ref().expect("opened above");
                        crate::journal::write_owned(connection, session_id, &record)
                    })();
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

    #[tokio::test]
    async fn shutdown_waits_for_the_last_queued_record() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let path = temp.path().join("journal.sqlite");
        let session = SessionId::new(kr_ipc::new_uuid());
        let journal = Journal::open(&path).unwrap();
        let writer = OwnedWriter::start(path, session).unwrap();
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
        // The thread opens when it has a record to write, so it has opened nothing yet.
        let writer = OwnedWriter::start(path.clone(), session).unwrap();
        let written = tokio::time::timeout(
            Duration::from_secs(60),
            writer.submit_acknowledged(record(1)),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!written, "a journal that is not there took the record");
        assert!(writer.last_write_failed());
        assert!(
            !path.exists(),
            "the thread made a new journal where the lost one stood"
        );

        // The journal that comes back is the one written to, at the thread's next try.
        std::fs::rename(&moved, &path).unwrap();
        let written = tokio::time::timeout(
            Duration::from_secs(60),
            writer.submit_acknowledged(record(2)),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(written, "the journal that came back refused the record");
        assert!(writer.finish_for_tests());
        assert_eq!(
            Journal::open(&path).unwrap().read_owned(session).unwrap(),
            Some(record(2))
        );
    }

    #[test]
    fn shutdown_reports_a_refused_final_write() {
        let temp = kr_ipc::testing::PrivateTempDir::create();
        let session = SessionId::new(kr_ipc::new_uuid());
        let writer = OwnedWriter::start(temp.path().join("journal.sqlite"), session).unwrap();
        writer.refuse_writes();
        writer.submit(record(1));
        assert!(!writer.finish_for_tests());
    }
}
