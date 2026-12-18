//! The one open of a host path for an offer: a regular file, with its facts, within a deadline.
//!
//! Neither the worker nor the controller calls [`open_host_file`] in this release.
//! The helper follows no links and reads the identity, size and modification time from
//! the handle it opens. On Windows it also checks that handle for a reparse point.
//!
//! An open of a path can wait for as long as a mount takes to answer. This module runs it as a job
//! of its own on a thread of its own, so no lock and no runtime thread of the caller is held while
//! it waits. The caller gives the deadline. When the deadline passes the caller is told the open
//! was too slow, and what the job finds later is dropped and changes nothing. At most four opens
//! stand at once in one process: the permit for each stays with its thread until the thread ends,
//! even after its caller has stopped waiting, so a mount that does not answer takes at most four
//! threads and a fifth caller is told at once that opens are busy.
//!
//! Every failure is one member of [`OpenRefusal`], a closed list with one fixed sentence for each.
//! No member holds the path, a name or the platform's own words, which hold the path.
//!
//! What an offer proves is limited by this open: it names the file that this open reached. It
//! cannot prove which file the person meant, because a folder on the way can be replaced by
//! another ordinary folder between the moment the person named the path and the moment of the
//! open.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use kr_protocol::ids::EnvironmentId;

use crate::authority::{AuthorisedFile, ObjectIdentity, open_host_path};

/// The most opens of a host path that stand at once in one process.
pub const MAX_OPENS_IN_FLIGHT: usize = 4;

/// Why an open of a host path was refused: the closed list of what a caller is ever told.
///
/// Each member has one fixed sentence, [`OpenRefusal::sentence`]. A member carries nothing: the
/// path, the names on it and the platform's own words are never kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpenRefusal {
    /// The path is not the full path of a file. It is relative, has a `..` part, has a NUL, is not
    /// text, or has a name that holds a path separator; or it ends in a separator or a `.` part,
    /// which is how a folder's path is written. On Windows it also covers a name with a colon, a
    /// name that ends in a dot or a space, and a prefix that is not a local drive (a share or a
    /// device). A text that was refused this way was not looked at, so it says nothing about what
    /// the entry is.
    NotFullPath,
    /// Nothing is there, or a name on the way is under a file.
    NotFound,
    /// The last name is a link.
    LinkAtName,
    /// A name on the way is a link.
    LinkOnWay,
    /// The path is a root, or the entry that the open found at it is a directory.
    Directory,
    /// The path names a pipe.
    Pipe,
    /// The path names a device.
    Device,
    /// The path names something else that is not a regular file, such as a socket.
    NotRegular,
    /// The operating system does not let this process read the file or a folder on the way.
    Denied,
    /// The file has no modification time that can be read as milliseconds since 1970.
    NoModifiedTime,
    /// Four opens already stand.
    Busy,
    /// The open did not finish before the caller's deadline.
    TooSlow,
    /// The open failed for a reason that is none of the above.
    Failed,
}

impl OpenRefusal {
    /// Returns the fixed sentence for this refusal.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::NotFullPath => "Give the full path of the file.",
            Self::NotFound => "That file was not found.",
            Self::LinkAtName => "That is a link to another file. Name the file it points to.",
            Self::LinkOnWay => {
                "A folder on the way to that file is a link. Name the file by its real path."
            }
            Self::Directory => "That is a folder, not a file.",
            Self::Pipe => "That is a pipe, not a file.",
            Self::Device => "That is a device, not a file.",
            Self::NotRegular => "That is not a regular file.",
            Self::Denied => "This computer does not let that file be read.",
            Self::NoModifiedTime => "That file has no modification time, so it cannot be offered.",
            Self::Busy => "Other files are being opened. Try again in a moment.",
            Self::TooSlow => "That file did not open in time. Try again.",
            Self::Failed => "That file could not be opened.",
        }
    }
}

impl std::fmt::Display for OpenRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.sentence())
    }
}

impl std::error::Error for OpenRefusal {}

/// What the open read from the handle it returned.
///
/// All three come from one reading of that handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostFileFacts {
    /// The file's device and its number on that device.
    pub identity: ObjectIdentity,
    /// The file's size in bytes.
    pub byte_len: u64,
    /// The file's modification time, in milliseconds since 1970.
    pub modified_ms: i64,
}

/// A regular file of the host, opened, with the facts that were read from its handle.
///
/// The two are made together by the open and cannot be paired by a caller: there is no way to give
/// one open's handle the facts of another, or to change the facts that came with a handle.
#[derive(Debug)]
pub struct OpenedHostFile {
    file: AuthorisedFile,
    facts: HostFileFacts,
}

impl OpenedHostFile {
    /// Pairs a handle with the facts that were read from that same handle.
    pub(crate) const fn new(file: AuthorisedFile, facts: HostFileFacts) -> Self {
        Self { file, facts }
    }

    /// Returns the facts that were read from the handle when it was opened.
    #[must_use]
    pub const fn facts(&self) -> HostFileFacts {
        self.facts
    }

    /// Returns the open handle, ready to be read.
    #[must_use]
    pub const fn file(&self) -> &AuthorisedFile {
        &self.file
    }

    /// Takes the handle and its facts apart, for a caller that reads the file.
    #[must_use]
    pub fn into_parts(self) -> (AuthorisedFile, HostFileFacts) {
        (self.file, self.facts)
    }
}

/// Opens a regular file of the host by its absolute path, within a deadline.
///
/// The descent starts at the root of the path and takes one name at a time without following a
/// link, so a link on the way and a link at the last name are each refused. A directory, a pipe, a
/// device and any other object that is not a regular file are refused too, and a pipe is refused at
/// once: the open does not wait for a writer. On Unix a path under `/dev` (and on Linux under
/// `/proc`) is refused as a device before anything is opened, because it names a descriptor or a
/// device and not a file of the path, and a device is refused by its name before it is opened. On
/// Linux and macOS a real name with a colon, a backslash, a space or a trailing dot opens
/// as it stands. On Windows a colon, a final dot and a final space are refused as
/// [`OpenRefusal::NotFullPath`], and a backslash separates names. The returned file carries its
/// identity, its size and its modification time, and a file with no modification time is refused.
///
/// The open runs as a job of its own with `deadline` for the caller to wait. The wait does not block
/// a thread of the caller's runtime. Past the deadline the answer is [`OpenRefusal::TooSlow`], and
/// the job's late result is dropped.
///
/// # Errors
///
/// Returns the member of [`OpenRefusal`] that says why the file was not opened.
pub async fn open_host_file(
    environment_id: EnvironmentId,
    path: &str,
    deadline: Duration,
) -> Result<OpenedHostFile, OpenRefusal> {
    open_within(&PROCESS_GATE, environment_id, path, deadline, || {}).await
}

/// The gate that holds every open of this process to [`MAX_OPENS_IN_FLIGHT`].
static PROCESS_GATE: LazyLock<Gate> = LazyLock::new(Gate::default);

/// Counts the opens that stand and hands out the permits for them.
#[derive(Clone, Debug, Default)]
struct Gate {
    standing: Arc<AtomicUsize>,
}

impl Gate {
    /// Takes a permit when fewer than [`MAX_OPENS_IN_FLIGHT`] stand, and never waits for one.
    fn take(&self) -> Option<Permit> {
        self.standing
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |standing| {
                (standing < MAX_OPENS_IN_FLIGHT).then_some(standing + 1)
            })
            .ok()
            .map(|_| Permit {
                standing: Arc::clone(&self.standing),
            })
    }
}

/// The right to one open, given back when the thread that holds it ends.
#[derive(Debug)]
struct Permit {
    standing: Arc<AtomicUsize>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.standing.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Runs the open as a job under `gate`, and waits for it without blocking the caller's thread.
///
/// `before_open` runs on the job's thread before the open starts. [`open_host_file`] gives it
/// nothing to do. A hold in it is how a case stands between the moment a path was made and the
/// moment it is opened, or keeps an open past its deadline.
async fn open_within<B>(
    gate: &Gate,
    environment_id: EnvironmentId,
    path: &str,
    deadline: Duration,
    before_open: B,
) -> Result<OpenedHostFile, OpenRefusal>
where
    B: FnOnce() + Send + 'static,
{
    let Some(permit) = gate.take() else {
        return Err(OpenRefusal::Busy);
    };
    let path = path.to_owned();
    let (answer, receiver) = tokio::sync::oneshot::channel();
    let started = std::thread::Builder::new()
        .name("host-file-open".to_owned())
        .spawn(move || {
            // The permit ends with this thread, whether the caller still waits or not, and also
            // when the open panics.
            let _permit = permit;
            before_open();
            // A caller that gave up has dropped the receiver: the late result, and the handle in
            // it, is dropped here and nothing else happens.
            drop(answer.send(open_host_path(environment_id, &path)));
        });
    if started.is_err() {
        // The closure, and the permit in it, went with the failed start.
        return Err(OpenRefusal::Failed);
    }
    match tokio::time::timeout(deadline, receiver).await {
        Ok(Ok(opened)) => opened,
        // The job ended without an answer: it panicked.
        Ok(Err(_)) => Err(OpenRefusal::Failed),
        Err(_) => Err(OpenRefusal::TooSlow),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;

    use kr_protocol::scalars::Uuid;

    use super::*;

    /// The longest any hold on a job's thread lasts, whether or not the case lets it go.
    const HOLD_BOUND: Duration = Duration::from_secs(5);
    /// The deadline of a case whose open must answer.
    const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
    /// The longest any case waits for an answer before it fails.
    const CASE_BOUND: Duration = Duration::from_secs(30);
    /// The deadline of a case whose open is held past it.
    const SHORT_DEADLINE: Duration = Duration::from_millis(50);

    fn environment() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([7; 16]))
    }

    /// A folder of the case's own, on the disk, named by its real path.
    fn folder() -> (tempfile::TempDir, PathBuf) {
        let held = tempfile::tempdir().expect("a temporary folder");
        let real = std::fs::canonicalize(held.path()).expect("the folder's real path");
        (held, real)
    }

    fn text(path: &Path) -> &str {
        path.to_str().expect("a path that is text")
    }

    /// Opens through a gate of the case's own, with the case's bound on the whole answer.
    async fn open_with<B>(
        gate: &Gate,
        path: &Path,
        deadline: Duration,
        before_open: B,
    ) -> Result<OpenedHostFile, OpenRefusal>
    where
        B: FnOnce() + Send + 'static,
    {
        tokio::time::timeout(
            CASE_BOUND,
            open_within(gate, environment(), text(path), deadline, before_open),
        )
        .await
        .expect("the open answered within the case's bound")
    }

    async fn open(path: &Path) -> Result<OpenedHostFile, OpenRefusal> {
        open_with(&Gate::default(), path, ANSWERS_WITHIN, || {}).await
    }

    /// The refusal of an open, or nothing when the file opened. The case asserts on it in its own
    /// body.
    async fn refused(path: &Path) -> Option<OpenRefusal> {
        open(path).await.err()
    }

    /// The refusal of an open of a path given as text through `gate`, or nothing when the file
    /// opened.
    async fn refused_text(gate: &Gate, path: &str) -> Option<OpenRefusal> {
        tokio::time::timeout(
            CASE_BOUND,
            open_within(gate, environment(), path, ANSWERS_WITHIN, || {}),
        )
        .await
        .expect("an answer within the case's bound")
        .err()
    }

    /// A hold for the job's thread: it waits until the case lets it go or its bound passes.
    fn hold() -> (mpsc::Sender<()>, impl FnOnce() + Send + 'static) {
        let (release, held) = mpsc::channel::<()>();
        (release, move || {
            // Let go either way: the case released the hold, or the bound passed.
            let _ = held.recv_timeout(HOLD_BOUND);
        })
    }

    /// Waits until `condition` holds, for at most the case's bound, one short step at a time.
    async fn until(what: &str, condition: impl Fn() -> bool) {
        for _ in 0..3_000 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what} did not happen within the case's bound");
    }

    impl Gate {
        fn standing(&self) -> usize {
            self.standing.load(Ordering::Acquire)
        }
    }

    #[tokio::test]
    async fn the_facts_equal_a_second_reading_of_the_same_file() {
        let (_held, base) = folder();
        let path = base.join("a plain file.bin");
        std::fs::write(&path, b"offered bytes").expect("a file");
        let opened = open(&path).await.expect("a regular file opens");
        let plain = std::fs::metadata(&path).expect("a second reading");
        let facts = opened.facts();
        assert_eq!(facts.byte_len, plain.len());
        assert_eq!(facts.byte_len, 13);
        let modified = plain
            .modified()
            .expect("a modification time")
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a time after 1970");
        assert_eq!(
            facts.modified_ms,
            i64::try_from(modified.as_millis()).expect("milliseconds that fit")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;

            assert_eq!(facts.identity.device, plain.dev());
            assert_eq!(facts.identity.file_id, plain.ino());
        }
        assert_eq!(facts.identity, opened.file().identity());
        assert_eq!(facts.byte_len, opened.file().byte_len());
        let (file, parted) = opened.into_parts();
        assert_eq!(parted, facts);
        // The handle is the file that was read about, and it reads from the start.
        let mut handle = file.into_handle();
        let mut content = String::new();
        std::io::Read::read_to_string(&mut handle, &mut content).expect("the handle reads");
        assert_eq!(content, "offered bytes");
        // The handle was opened for reading alone: a write through it fails.
        assert!(std::io::Write::write(&mut handle, b"changed").is_err());
        assert_eq!(
            std::fs::read(&path).expect("the file reads"),
            b"offered bytes"
        );
    }

    // The only case that goes through the process's own gate, so no other case can hold its permits.
    #[tokio::test]
    async fn the_public_open_answers_for_a_regular_file_and_stands_under_the_process_gate() {
        let (_held, base) = folder();
        let path = base.join("file.txt");
        std::fs::write(&path, b"x").expect("a file");
        let opened = open_host_file(environment(), text(&path), ANSWERS_WITHIN)
            .await
            .expect("a regular file opens");
        assert_eq!(opened.facts().byte_len, 1);
        until("the first open's end", || PROCESS_GATE.standing() == 0).await;
        // With the four permits of the process taken, the public open is busy at once.
        let permits: Vec<Permit> = (0..4)
            .map(|_| PROCESS_GATE.take().expect("a permit of the process gate"))
            .collect();
        let busy = open_host_file(environment(), text(&path), ANSWERS_WITHIN).await;
        assert_eq!(busy.err(), Some(OpenRefusal::Busy));
        // With them given back it opens again.
        drop(permits);
        let again = open_host_file(environment(), text(&path), ANSWERS_WITHIN).await;
        assert_eq!(
            again.expect("an open after the permits").facts().byte_len,
            1
        );
    }

    #[tokio::test]
    async fn a_job_that_panics_answers_failed_and_gives_its_permit_back() {
        let (_held, base) = folder();
        let path = base.join("file.txt");
        std::fs::write(&path, b"x").expect("a file");
        let gate = Gate::default();
        let answer = open_with(&gate, &path, ANSWERS_WITHIN, || {
            panic!("a hold that fails, as a job that panics")
        })
        .await;
        assert_eq!(answer.err(), Some(OpenRefusal::Failed));
        until("the panicking job's end", || gate.standing() == 0).await;
        // A new open on the same gate answers as before.
        let again = open_with(&gate, &path, ANSWERS_WITHIN, || {}).await;
        assert_eq!(again.expect("an open after the panic").facts().byte_len, 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_root_of_the_file_system_is_a_folder_not_a_file() {
        let gate = Gate::default();
        for path in ["/", "//"] {
            assert_eq!(
                refused_text(&gate, path).await,
                Some(OpenRefusal::Directory),
                "{path:?} should be refused as a folder"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_at_the_last_name_is_refused() {
        let (_held, base) = folder();
        std::fs::write(base.join("real.txt"), b"real").expect("a file");
        std::os::unix::fs::symlink("real.txt", base.join("link.txt")).expect("a link");
        assert_eq!(
            refused(&base.join("link.txt")).await,
            Some(OpenRefusal::LinkAtName)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_on_the_way_is_refused() {
        let (_held, base) = folder();
        std::fs::create_dir(base.join("real")).expect("a folder");
        std::fs::write(base.join("real").join("file.txt"), b"real").expect("a file");
        std::os::unix::fs::symlink("real", base.join("way")).expect("a link");
        assert_eq!(
            refused(&base.join("way").join("file.txt")).await,
            Some(OpenRefusal::LinkOnWay)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_swapped_into_a_parent_before_the_open_is_refused() {
        let (_held, base) = folder();
        std::fs::create_dir(base.join("parent")).expect("a folder");
        std::fs::write(base.join("parent").join("file.txt"), b"first").expect("a file");
        std::fs::create_dir(base.join("elsewhere")).expect("a folder");
        std::fs::write(base.join("elsewhere").join("file.txt"), b"other").expect("a file");
        // The path is made now, while `parent` is an ordinary folder.
        let path = base.join("parent").join("file.txt");
        // Inside the job, after the path was made and before the open, the folder is moved away
        // and a link to another folder takes its name. The link is relative, so that a step that
        // followed it would reach the other folder's file and open it.
        let swap = {
            let base = base.clone();
            move || {
                std::fs::rename(base.join("parent"), base.join("moved")).expect("the move");
                std::os::unix::fs::symlink("elsewhere", base.join("parent")).expect("the link");
            }
        };
        let answer = open_with(&Gate::default(), &path, ANSWERS_WITHIN, swap).await;
        assert_eq!(answer.err(), Some(OpenRefusal::LinkOnWay));
    }

    #[tokio::test]
    async fn a_directory_is_refused() {
        let (_held, base) = folder();
        std::fs::create_dir(base.join("folder")).expect("a folder");
        assert_eq!(
            refused(&base.join("folder")).await,
            Some(OpenRefusal::Directory)
        );
        assert_eq!(refused(&base).await, Some(OpenRefusal::Directory));
    }

    // The pipe is made with the platform call that the crate's safe wrapper offers on Linux alone.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_pipe_is_refused_at_once_and_the_open_does_not_wait_for_a_writer() {
        use std::os::unix::fs::OpenOptionsExt as _;

        let (_held, base) = folder();
        let path = base.join("pipe");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &path,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .expect("a pipe");
        // The case's own limit: an open that waits for a writer is answered as too slow by it, and
        // the case fails there instead of waiting.
        let answer = open_with(&Gate::default(), &path, Duration::from_secs(3), || {}).await;
        // Whatever the open did, a writer is opened now so that a job stuck in the open ends. With
        // no reader stuck there, this open finds none and fails, which is the answer wanted.
        drop(
            std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path),
        );
        assert_eq!(answer.err(), Some(OpenRefusal::Pipe));
    }

    // A socket does not open (the platform answers that no device stands behind it), so the object
    // is named by its kind, without following it, and not read as another failure.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_socket_is_refused_as_not_a_regular_file() {
        let (_held, base) = folder();
        // A short name: a socket's path has a length limit of about a hundred bytes.
        let path = base.join("s.sock");
        // A socket file of the case's own folder, made by binding; nothing connects to it.
        let _socket = std::os::unix::net::UnixListener::bind(&path).expect("a socket");
        assert_eq!(refused(&path).await, Some(OpenRefusal::NotRegular));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_device_is_refused() {
        assert_eq!(
            refused(Path::new("/dev/null")).await,
            Some(OpenRefusal::Device)
        );
    }

    // The look at a name, by itself: it refuses a device and leaves a regular file and a name that
    // is not there to the open that follows. It opens nothing but folders.
    #[cfg(unix)]
    #[test]
    fn the_look_at_a_name_refuses_a_device_and_leaves_the_rest_to_the_open() {
        use cap_std::ambient_authority;
        use cap_std::fs::Dir;

        let devices =
            Dir::open_ambient_dir("/dev", ambient_authority()).expect("the device folder");
        assert_eq!(
            crate::authority::refuse_device_by_name(&devices, "null"),
            Err(OpenRefusal::Device)
        );
        let (_held, base) = folder();
        std::fs::write(base.join("file.txt"), b"x").expect("a file");
        let here = Dir::open_ambient_dir(&base, ambient_authority()).expect("the case's folder");
        assert_eq!(
            crate::authority::refuse_device_by_name(&here, "file.txt"),
            Ok(())
        );
        assert_eq!(
            crate::authority::refuse_device_by_name(&here, "absent"),
            Ok(())
        );
    }

    // Call the job's synchronous open on this thread so the flag sees only this test's opens.
    // The handle check alone would also refuse /dev/null, but only after the open. The device is
    // named below the refusal of the device folders, which answers first for any path under /dev,
    // so that only the look at the last name can refuse it before the open.
    #[cfg(unix)]
    #[test]
    fn a_device_that_is_named_directly_is_refused_before_it_is_opened() {
        use crate::authority::{LEAF_OPEN_ATTEMPTED, open_below_the_device_folders};

        let (_held, base) = folder();
        let file = base.join("file.txt");
        std::fs::write(&file, b"x").expect("a file");
        LEAF_OPEN_ATTEMPTED.set(false);
        open_host_path(environment(), text(&file)).expect("a regular file opens");
        assert!(LEAF_OPEN_ATTEMPTED.replace(false));

        assert!(matches!(
            open_below_the_device_folders(environment(), Path::new("/"), &["dev", "null"]),
            Err(OpenRefusal::Device)
        ));
        assert!(!LEAF_OPEN_ATTEMPTED.get(), "attempted to open a device");
    }

    // `/dev/fd/N` names a descriptor that this process holds, and an open of it returns a copy of
    // that descriptor, which the check of the handle would take for a file. The path is refused
    // before anything is opened, and the flag shows that no leaf was.
    #[cfg(unix)]
    #[test]
    fn a_descriptor_under_the_device_folder_is_refused_before_it_is_opened() {
        use crate::authority::LEAF_OPEN_ATTEMPTED;

        LEAF_OPEN_ATTEMPTED.set(false);
        for path in ["/dev/fd/0", "/dev/fd/3"] {
            assert!(
                matches!(
                    open_host_path(environment(), path),
                    Err(OpenRefusal::Device)
                ),
                "{path}"
            );
        }
        assert!(!LEAF_OPEN_ATTEMPTED.get(), "attempted to open a descriptor");
    }

    #[cfg(unix)]
    #[test]
    fn the_standard_input_under_the_device_folder_is_refused_before_it_is_opened() {
        use crate::authority::LEAF_OPEN_ATTEMPTED;

        LEAF_OPEN_ATTEMPTED.set(false);
        assert!(matches!(
            open_host_path(environment(), "/dev/stdin"),
            Err(OpenRefusal::Device)
        ));
        assert!(!LEAF_OPEN_ATTEMPTED.get(), "attempted to open the input");
    }

    // On Linux the same descriptors are also reached through the process folder.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_descriptor_under_the_process_folder_is_refused_before_it_is_opened() {
        use crate::authority::LEAF_OPEN_ATTEMPTED;

        LEAF_OPEN_ATTEMPTED.set(false);
        assert!(matches!(
            open_host_path(environment(), "/proc/self/fd/0"),
            Err(OpenRefusal::Device)
        ));
        assert!(!LEAF_OPEN_ATTEMPTED.get(), "attempted to open a descriptor");
    }

    // The refusal reads the path from its root. A project folder that is named `dev` is an ordinary
    // folder below another one, and a file in it opens.
    #[cfg(unix)]
    #[test]
    fn a_folder_named_dev_below_another_folder_still_opens() {
        use crate::authority::LEAF_OPEN_ATTEMPTED;

        let (_held, base) = folder();
        let project = base.join("dev");
        std::fs::create_dir(&project).expect("a folder");
        let file = project.join("fd");
        std::fs::write(&file, b"x").expect("a file");
        LEAF_OPEN_ATTEMPTED.set(false);
        open_host_path(environment(), text(&file)).expect("a file in a folder named dev opens");
        assert!(LEAF_OPEN_ATTEMPTED.replace(false));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_name_the_portable_rules_refuse_opens_as_it_stands() {
        let (_held, base) = folder();
        for name in [
            "with a colon: here.txt",
            "back\\slash.txt",
            "trailing.",
            "two  spaces",
        ] {
            std::fs::write(base.join(name), name.as_bytes()).expect("a file");
            let opened = open(&base.join(name))
                .await
                .unwrap_or_else(|refusal| panic!("{name} should open: {refusal}"));
            assert_eq!(
                opened.facts().byte_len,
                u64::try_from(name.len()).expect("a size")
            );
        }
        std::fs::create_dir(base.join("a folder: with a colon")).expect("a folder");
        std::fs::write(
            base.join("a folder: with a colon").join("inner file.txt"),
            b"in",
        )
        .expect("a file");
        let inner = base.join("a folder: with a colon").join("inner file.txt");
        assert_eq!(open(&inner).await.expect("opens").facts().byte_len, 2);
    }

    #[tokio::test]
    async fn a_file_that_is_not_there_is_not_found() {
        let (_held, base) = folder();
        std::fs::write(base.join("file.txt"), b"x").expect("a file");
        assert_eq!(
            refused(&base.join("absent.txt")).await,
            Some(OpenRefusal::NotFound)
        );
        assert_eq!(
            refused(&base.join("absent").join("file.txt")).await,
            Some(OpenRefusal::NotFound)
        );
        // A name beneath a file is a name that is not there.
        assert_eq!(
            refused(&base.join("file.txt").join("beneath")).await,
            Some(OpenRefusal::NotFound)
        );
    }

    #[tokio::test]
    async fn a_path_that_is_not_a_full_path_is_refused() {
        let (_held, base) = folder();
        let gate = Gate::default();
        for path in [
            "",
            "relative/file.txt",
            "file.txt",
            "./file.txt",
            &format!("{}/../file.txt", base.display()),
            &format!("{}/file\0.txt", base.display()),
        ] {
            assert_eq!(
                refused_text(&gate, path).await,
                Some(OpenRefusal::NotFullPath),
                "{path:?} should be refused as not a full path"
            );
        }
        // Each job that refused a path has ended and given its permit back.
        until("the refusing jobs' end", || gate.standing() == 0).await;
    }

    #[tokio::test]
    async fn a_path_that_ends_in_a_separator_is_refused_as_not_a_full_path_before_any_open() {
        let (_held, base) = folder();
        std::fs::write(base.join("file.txt"), b"x").expect("a file");
        std::fs::create_dir(base.join("folder")).expect("a folder");
        let separator = std::path::MAIN_SEPARATOR_STR;
        let file = format!("{}{separator}file.txt", base.display());
        let folder_path = format!("{}{separator}folder", base.display());
        let gate = Gate::default();
        // The file is there and the text ends as a folder's path does: none of these opens it, and
        // none says what the entry is, because nothing looked at it. The same goes for a folder
        // that is there and for a name that is not.
        for path in [
            format!("{file}{separator}"),
            format!("{file}{separator}{separator}"),
            format!("{file}{separator}.{separator}"),
            format!("{folder_path}{separator}"),
            format!("{}{separator}absent{separator}", base.display()),
        ] {
            assert_eq!(
                refused_text(&gate, &path).await,
                Some(OpenRefusal::NotFullPath),
                "{path:?} should be refused as not a full path"
            );
        }
        // Named without the ending, the file opens and the folder is found to be a folder.
        assert_eq!(refused_text(&gate, &file).await, None);
        assert_eq!(
            refused_text(&gate, &folder_path).await,
            Some(OpenRefusal::Directory)
        );
    }

    #[tokio::test]
    async fn a_path_that_ends_in_a_dot_name_is_refused_as_not_a_full_path_before_any_open() {
        let (_held, base) = folder();
        std::fs::write(base.join("file.txt"), b"x").expect("a file");
        let separator = std::path::MAIN_SEPARATOR_STR;
        let file = format!("{}{separator}file.txt", base.display());
        let gate = Gate::default();
        for path in [
            format!("{file}{separator}."),
            format!("{}{separator}.", base.display()),
        ] {
            assert_eq!(
                refused_text(&gate, &path).await,
                Some(OpenRefusal::NotFullPath),
                "{path:?} should be refused as not a full path"
            );
        }
        // A name that only starts with a dot is a name, and opens.
        std::fs::write(base.join(".hidden"), b"x").expect("a file");
        let hidden = format!("{}{separator}.hidden", base.display());
        assert_eq!(refused_text(&gate, &hidden).await, None);
    }

    // The forms of a Windows path that cannot be held to one name that means the same to every
    // reader, or to a local drive. This case runs on the hosted Windows job alone: no job of the
    // build host can run it.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_windows_path_with_a_separator_in_a_name_a_stream_or_a_foreign_prefix_is_refused() {
        let (_held, base) = folder();
        std::fs::write(base.join("file.txt"), b"x").expect("a file");
        let base = base.display().to_string();
        let gate = Gate::default();
        for path in [
            // The real path of a folder is verbatim, which splits at a backslash alone: each of
            // these has a `/` inside a name, and the first also a `..` that no part shows.
            format!("{base}/../file.txt"),
            format!("{base}/file.txt"),
            // A stream of a file that is there, and its main stream by name.
            format!("{base}\\file.txt:hidden"),
            format!("{base}\\file.txt::$DATA"),
            // A final dot or space: the system's ordinary open drops it and opens `file.txt`, so
            // the file that the person sees is not the literal name that the descent would open.
            format!("{base}\\file.txt."),
            format!("{base}\\file.txt "),
            // A share, a device and two other verbatim forms.
            r"\\server\share\file.txt".to_owned(),
            r"\\.\pipe\offered".to_owned(),
            r"\\?\UNC\server\share\file.txt".to_owned(),
            r"\\?\GLOBALROOT\Device\file.txt".to_owned(),
        ] {
            assert_eq!(
                refused_text(&gate, &path).await,
                Some(OpenRefusal::NotFullPath),
                "{path:?} should be refused as not a full path"
            );
        }
        // The same file by its plain name opens.
        let plain = format!("{base}\\file.txt");
        assert_eq!(refused_text(&gate, &plain).await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_or_folder_nobody_may_read_is_refused_for_permission() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let (_held, base) = folder();
        std::fs::create_dir(base.join("closed")).expect("a folder");
        std::fs::write(base.join("closed").join("file.txt"), b"x").expect("a file");
        std::fs::write(base.join("sealed.txt"), b"x").expect("a file");
        // An account that may read everything cannot show a refusal.
        if std::fs::metadata(base.join("sealed.txt"))
            .expect("a reading")
            .uid()
            == 0
        {
            eprintln!("skipped: this account may read every file");
            return;
        }
        let mode = |path: PathBuf, bits: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits))
                .expect("a mode of the case's own file");
        };
        mode(base.join("closed"), 0o000);
        mode(base.join("sealed.txt"), 0o000);
        let on_the_way = open(&base.join("closed").join("file.txt")).await;
        let at_the_name = open(&base.join("sealed.txt")).await;
        // Put back what the case closed, so the folder can be removed.
        mode(base.join("closed"), 0o700);
        mode(base.join("sealed.txt"), 0o600);
        assert_eq!(on_the_way.err(), Some(OpenRefusal::Denied));
        assert_eq!(at_the_name.err(), Some(OpenRefusal::Denied));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_root_the_system_will_not_let_the_process_reach_is_refused_for_permission() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let (_held, base) = folder();
        let inner = base.join("closed").join("inner");
        std::fs::create_dir_all(&inner).expect("folders");
        // An account that may read everything cannot show a refusal.
        if std::fs::metadata(&inner).expect("a reading").uid() == 0 {
            eprintln!("skipped: this account may read every file");
            return;
        }
        let mode = |bits: u32| {
            std::fs::set_permissions(base.join("closed"), std::fs::Permissions::from_mode(bits))
                .expect("a mode of the case's own folder");
        };
        // The root is the folder beneath one that nobody may search.
        mode(0o000);
        let answer = crate::authority::open_host_root(&inner);
        // Put back what the case closed, so the folder can be removed.
        mode(0o700);
        assert_eq!(answer.err(), Some(OpenRefusal::Denied));
    }

    #[tokio::test]
    async fn a_file_with_no_usable_modification_time_is_refused() {
        let (_held, base) = folder();
        let path = base.join("old.txt");
        let file = std::fs::File::create(&path).expect("a file");
        // A time before 1970 is not milliseconds since 1970.
        file.set_modified(std::time::UNIX_EPOCH - Duration::from_secs(86_400))
            .expect("a time before 1970");
        drop(file);
        assert_eq!(refused(&path).await, Some(OpenRefusal::NoModifiedTime));
    }

    #[tokio::test]
    async fn an_open_held_past_its_deadline_answers_too_slow_and_the_late_result_has_no_effect() {
        let (_held, base) = folder();
        let path = base.join("file.txt");
        std::fs::write(&path, b"late").expect("a file");
        let gate = Gate::default();
        let (release, held) = hold();
        let answer = open_with(&gate, &path, SHORT_DEADLINE, held).await;
        assert_eq!(answer.err(), Some(OpenRefusal::TooSlow));
        // The caller has its answer and the job has not ended: its permit stays with its thread.
        assert_eq!(gate.standing(), 1);
        drop(release);
        // The job finishes, its result goes nowhere, and its permit is given back.
        until("the late job's end", || gate.standing() == 0).await;
        // A new open on the same gate answers as before.
        let again = open_with(&gate, &path, ANSWERS_WITHIN, || {}).await;
        assert_eq!(
            again.expect("an open after the late one").facts().byte_len,
            4
        );
    }

    #[tokio::test]
    async fn the_fifth_of_five_opens_at_once_is_busy() {
        let (_held, base) = folder();
        let path = base.join("file.txt");
        std::fs::write(&path, b"x").expect("a file");
        let gate = Gate::default();
        let mut releases = Vec::new();
        let mut standing = Vec::new();
        // The limit is four, asserted by a number of its own and not by the constant under test.
        for _ in 0..4 {
            let (release, held) = hold();
            releases.push(release);
            let gate = gate.clone();
            let path = path.clone();
            standing.push(tokio::spawn(async move {
                open_with(&gate, &path, ANSWERS_WITHIN, held).await
            }));
        }
        until("four opens standing", || gate.standing() == 4).await;
        let fifth = open_with(&gate, &path, ANSWERS_WITHIN, || {}).await;
        assert_eq!(fifth.err(), Some(OpenRefusal::Busy));
        // The four that stand are not disturbed: let them go, and each opens.
        drop(releases);
        for open in standing {
            let opened = open.await.expect("the task ended");
            assert!(opened.is_ok(), "an open that stood should answer");
        }
        until("the four opens' end", || gate.standing() == 0).await;
        // With the permits given back a new open is taken.
        assert!(open_with(&gate, &path, ANSWERS_WITHIN, || {}).await.is_ok());
    }

    #[test]
    fn each_refusal_has_its_one_fixed_sentence() {
        let sentences = [
            (OpenRefusal::NotFullPath, "Give the full path of the file."),
            (OpenRefusal::NotFound, "That file was not found."),
            (
                OpenRefusal::LinkAtName,
                "That is a link to another file. Name the file it points to.",
            ),
            (
                OpenRefusal::LinkOnWay,
                "A folder on the way to that file is a link. Name the file by its real path.",
            ),
            (OpenRefusal::Directory, "That is a folder, not a file."),
            (OpenRefusal::Pipe, "That is a pipe, not a file."),
            (OpenRefusal::Device, "That is a device, not a file."),
            (OpenRefusal::NotRegular, "That is not a regular file."),
            (
                OpenRefusal::Denied,
                "This computer does not let that file be read.",
            ),
            (
                OpenRefusal::NoModifiedTime,
                "That file has no modification time, so it cannot be offered.",
            ),
            (
                OpenRefusal::Busy,
                "Other files are being opened. Try again in a moment.",
            ),
            (
                OpenRefusal::TooSlow,
                "That file did not open in time. Try again.",
            ),
            (OpenRefusal::Failed, "That file could not be opened."),
        ];
        for (refusal, sentence) in sentences {
            assert_eq!(refusal.sentence(), sentence);
            assert_eq!(refusal.to_string(), sentence);
        }
    }

    #[tokio::test]
    async fn no_refusal_holds_the_path_or_a_name_on_it() {
        let (_held, base) = folder();
        let marker = "marker-name-that-must-not-leak";
        let path = base.join(marker).join(format!("{marker}.txt"));
        let refusal = refused(&path)
            .await
            .expect("a path that is not there is refused");
        for shown in [refusal.to_string(), format!("{refusal:?}")] {
            assert!(!shown.contains(marker), "the refusal shows a name: {shown}");
            assert!(
                !shown.contains(text(&base)),
                "the refusal shows the path: {shown}"
            );
        }
    }
}
