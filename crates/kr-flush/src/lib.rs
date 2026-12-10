//! The directory flush and the file lock every local store makes its files safe with.
//!
//! A file's contents are flushed through the file itself. Its name is an entry in the directory that
//! holds it, so a creation, a replacement or a removal is on disk only once that directory is. Every
//! store on this host flushes its directories here, on every platform, so what a flush opens and
//! what it asks for is decided in one place.
//!
//! Two stores never write one set of files at once, and a file that was published is never
//! replaced by a later publication. Both rules are kept here, one way for each need of a platform:
//! [`lock`] holds a store's lock, and [`publish_without_replacing`] gives a complete file its first
//! name. Neither is left to the standard library's file lock or to a hard link, because a phone
//! running Android has neither: its file lock is not supported, and its security policy refuses a
//! hard link inside an application's own directory.
//!
//! The same crate holds the other thing every local SQLite store needs from the file system and
//! nothing else of the host provides: opening a store whose index cannot be made ready the moment
//! it is asked, and asking again (the `release` module, with the `sqlite` feature).
//!
//! This crate depends on no other crate of this host, so every one of them can reach it, the
//! cryptography crate's directory store included.

pub mod lock;

use std::path::Path;

#[cfg(feature = "sqlite")]
pub mod release;

/// What kind of name a directory flush makes durable.
///
/// Unix flushes a directory the same way whatever changed in it. Windows flushes a directory only
/// through a handle that may change it, and the handle asks for the one right the change used: an
/// account can hold the right to add a directory where it may not add a file, as every account
/// does at the root of the system drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameKind {
    /// The name of a file, created, replaced or removed.
    File,
    /// The name of a directory, created.
    Directory,
}

/// Flushes a directory to disk after a name inside it was created, replaced or removed, so the
/// change survives a crash.
///
/// A file's contents are flushed through the file itself. Its name is an entry in the directory,
/// and without this a crash can leave the name missing, or the old name in place, while the
/// contents are safe. On Windows the directory is opened with the backup semantics that let a
/// program open one at all, holding only the right `kind` names, and the flush is then asked of the
/// operating system through that handle, which refuses a handle that may not change the directory.
///
/// # Errors
///
/// Returns the operating system's error when the directory cannot be opened or flushed.
pub fn flush_directory(directory: &Path, kind: NameKind) -> std::io::Result<()> {
    #[cfg(feature = "testing")]
    if testing::refuses_flushes_of(directory) {
        return Err(std::io::Error::other("a test made this flush fail"));
    }
    #[cfg(unix)]
    {
        let _ = kind;
        std::fs::File::open(directory)?.sync_all()
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY};

        flush_through(
            directory,
            match kind {
                NameKind::File => FILE_ADD_FILE,
                NameKind::Directory => FILE_ADD_SUBDIRECTORY,
            },
        )
    }
}

/// Whether the failure `error` of the flush of `directory`, a directory on the way to a store's
/// directory, may be passed over: one of the two grounds below is met, and the walk goes on to the
/// next name.
///
/// A walk from the root of a path to a store makes each name on it durable with
/// [`flush_directory`], and some of the directories on the way belong to the system: this process
/// may reach through them, and may neither flush them nor add a name to them. It is refused `/data`
/// on Android, may not add to `C:\Users` on Windows, and is refused `/private` inside the sandbox
/// of an iPhone application. What becomes of the flush of such a directory is no concern of the
/// walk's. A failure that neither ground below covers is reported, because the names in the
/// directory may be this process's own.
///
/// On Unix a failure is passed over on one of two grounds, and on no other. Ground 1 holds on every
/// system, ground 2 on a build for an iOS device alone. Five things decide it. The owner of the
/// directory is another account's, or not (this account's, or the system did not say). The write
/// test is `access(W_OK)`, which succeeds, fails with EPERM, fails with EACCES or EROFS, or fails
/// otherwise: a failure to ask is not proof that writing is forbidden. The flush's own error is
/// read for whether it was EPERM, by its raw error number: the kind of error also holds EACCES.
/// Owner and write test are both about the real user, which is the user every process of this
/// product runs as; the effective user is the same one. The build is for an iOS device or it is
/// not: a build for an iOS device is a build for an iPhone or an iPad, and the same build where a
/// Mac runs it, and it is neither the simulator's build nor Mac Catalyst's. The directory lies
/// above this process's home or it does not: the home is `HOME` made real, kept for the process
/// once it has been made, and a directory is above it when the home lies below the directory by
/// path components; the home itself is not above it. The home is looked for only where ground 2
/// can use it: on a build for an iOS device, after a flush that failed with EPERM. The grounds:
///
/// 1. Another account owns the directory, and the write test fails with EACCES or EROFS: the
///    permissions, or a read-only filesystem, keep this process out of a directory that is not its
///    account's. The flush's error does not matter: a refusal of the flush by the security policy
///    (it refuses `/` to an Android application) and a filesystem that cannot flush a directory at
///    all (the system's root, for another program) are passed over alike. This is the ground the
///    walk always had.
/// 2. The build is for an iOS device, the flush itself failed with EPERM, and the directory is
///    above this process's home. Neither the owner nor the write test is part of this ground:
///    their answers do not matter to it. It rests on an assumption: the system sets `HOME` to the
///    container that it made for the application, and the application makes no name above it, so
///    no name in a directory above the home is this process's, and a flush of one that the system
///    refused has nothing to make durable. Nothing in the phone's application sets `HOME`. A
///    `HOME` below a folder that this product made, or in which it makes a folder for a store, is
///    outside the assumption. The ground never reaches the home or a folder in it.
///
/// Off a device there is no second ground. No shipped build off an iOS device runs in a sandbox
/// that refuses with EPERM: macOS and Linux ship with none, and Android's policy answers EACCES,
/// which ground 1 decides. Only a test of this crate does: its sandbox case runs a Mac test build
/// under such a sandbox. The refusal of a directory by a sandbox does not show that this process
/// cannot add a name to it (measured below), so a process that made its own home in a refused
/// directory would lose the flush of a name it made. A refusal by a sandbox is reported there,
/// unless ground 1 applies, as it was before this part.
///
/// The two grounds as a table:
///
/// | directory | build | flush | write test | passed over |
/// |---|---|---|---|---|
/// | another account's | any | any | EACCES or EROFS | yes, ground 1 |
/// | above this process's home | for an iOS device | EPERM | any answer | yes, ground 2 |
/// | every other case | | | | no |
///
/// Every other flush failure is reported. The flush's one error does not say which step failed, the
/// open or the sync, so no rule here speaks of a directory that opened. Where ground 1 does not
/// apply, that includes a flush refused with EPERM off a device, whatever the write test says and
/// wherever the directory lies;
/// on a device, a directory that is not above this process's home, the home itself and a folder in
/// it, and a flush that failed another way than with EPERM; and a directory of this account's own
/// that the permissions refuse, where ground 2 does not cover it (its owner can change the mode,
/// and the names in it may be its own). EPERM comes from a policy of the system, a sandbox on
/// Darwin, but also from a file flag that locks a directory (the immutable flag on Linux, the
/// user's lock flag on macOS) and from a filter of system calls, where a plain permission check
/// answers EACCES. A directory so locked still opens, this process may have made names in it before
/// it was locked, and a flush of it that fails by an input or output error is reported, unless
/// ground 1 applies.
///
/// What the device showed: on an iPhone, with a build of this product, the flush of `/private`
/// failed with EPERM. The report also shows that the walk got past `/`, whose flush succeeded or
/// was passed over, and that its look at `/private` succeeded. That is the whole of what a device
/// has shown, and the flush it shows failing is of that one directory. The folders below it, their
/// owner and what the sandbox answers there are the system's known behaviour, not measured here: an
/// iPhone application's records lie under `/private/var/mobile/Containers/Data/Application/`, its
/// sandbox lets it reach through the directories above its own container and refuses to open them,
/// and every application runs as one account, `mobile`, which owns `/private/var/mobile` and the
/// directories below it down to the container. The owner then says nothing about what the sandbox
/// keeps the application out of, and ground 2 does not use it.
///
/// Measured on macOS 27 with plain programs, with no sandbox and then under `sandbox-exec`: with no
/// sandbox, the write test on `/private` fails with EACCES and the directory can be opened and
/// inspected. Under a profile that denies reading and writing it, the write test fails with EPERM,
/// opening it fails with EPERM, and inspecting it still works. Under a profile that denies its
/// metadata as well, inspecting it fails with EPERM too. The write test on `/` fails with EROFS in
/// each case. Under the profile that denies reading and writing a directory by its own path, a new
/// name made inside that directory succeeds: the sandbox checks a new name by the new name's own
/// path, so a write test that fails with EPERM does not show that this process cannot add a name
/// there. The system's path resolver, the call that `canonicalize` makes to make `HOME` real, makes
/// a home below that directory real, by its real spelling and through a link; under a profile that
/// denies the metadata as well it fails with EPERM, and there is then no home.
///
/// Each ground rests on what is stated here, and no more is claimed. Under ground 1 the directory
/// is another account's, and its permissions, or a read-only filesystem, keep this process out of
/// it now. Ground 2 rests on its assumption, which is a condition and not an established fact:
/// where `HOME` is the container that the system made, no name above it is this process's.
/// Neither ground claims that a refusal lasts, or that a refused directory refuses every name in
/// it.
///
/// Four reports are not cured here, and the step word of the pairing store's message, with the
/// path and the build's number, says which one a device shows.
///
/// 1. `inspect <folder>`: the sandbox refused the walk's look at a name deeper on the way. The walk
///    flushes, or passes over, the directory that holds a name, then looks at the name, then goes
///    into it; it needs the look to tell a link.
/// 2. `flush <folder>` where the folder is the home or lies inside it: the walk reports it, unless
///    ground 1 applies, because ground 2 never reaches the home or a folder in it.
/// 3. `open <store folder>/lock: Operation not permitted`: the store's own lock file, not a
///    directory on the way. Data protection before the first unlock after a restart is a possible
///    cause; no report here tells it from another.
/// 4. `flush <a folder above the container>: Operation not permitted` on a device: ground 2 did not
///    cover the folder, because the home could not be made real or the folder is not above it. It
///    has the same words as the report before this part, and as report 2: the step word with the
///    path tells it from report 2, and the build's number tells it from the report before this
///    part. Where the metadata of a folder down to the home is refused, the path resolver fails
///    with EPERM (measured above); if that happens before any success was kept there is no home,
///    and this report shows. A home kept earlier is not taken away by a later refused look.
///
/// The directory a store works in is not on the way: a failure there is always reported.
#[cfg(unix)]
#[must_use]
pub fn may_pass_over(directory: &Path, error: &std::io::Error) -> bool {
    passed_over_as(THIS_BUILD, directory, error)
}

/// The whole answer of [`may_pass_over`] for a given system: the owner of `directory`, the write
/// test, the flush's error, the lookup of the home and the decision. [`may_pass_over`] calls it
/// with the system of this build and nothing else, so no caller chooses the system; the cases of
/// this crate call it with each.
#[cfg(unix)]
fn passed_over_as(system: System, directory: &Path, error: &std::io::Error) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let owner = match std::fs::metadata(directory) {
        Ok(metadata) if metadata.uid() != rustix::process::getuid().as_raw() => Owner::Another,
        _ => Owner::NotAnother,
    };
    let write_test = match rustix::fs::access(directory, rustix::fs::Access::WRITE_OK) {
        Ok(()) => WriteTest::Succeeds,
        Err(rustix::io::Errno::PERM) => WriteTest::NotPermitted,
        Err(rustix::io::Errno::ACCESS | rustix::io::Errno::ROFS) => WriteTest::Denied,
        Err(_) => WriteTest::FailsOtherwise,
    };
    let flush = flush_failure(error);
    // The home is looked for only where ground 2 can use it: on a build for an iOS device, after a
    // flush that failed with EPERM.
    let home = if system == System::IosDevice && flush == Flush::NotPermitted {
        home_of(directory, real_home())
    } else {
        Home::NotStrictAncestor
    };
    keeps_this_process_out(owner, flush, write_test, system, home)
}

/// Whether this build is for an iOS device: an iPhone or an iPad, and the same build where a Mac
/// runs it. It is neither the simulator's build nor Mac Catalyst's. No condition of the build can
/// tell a phone from a Mac that runs the phone's build, and the reason of ground 2 of
/// [`may_pass_over`] holds on each: the application runs in a container sandbox below directories
/// that the system made.
#[cfg(unix)]
const BUILT_FOR_AN_IOS_DEVICE: bool = cfg!(all(
    target_os = "ios",
    not(target_abi = "sim"),
    not(target_abi = "macabi")
));

/// The system of this build, which [`may_pass_over`] asks about.
#[cfg(unix)]
const THIS_BUILD: System = if BUILT_FOR_AN_IOS_DEVICE {
    System::IosDevice
} else {
    System::Other
};

/// A build for an iOS device chooses [`System::IosDevice`], so that the phone keeps ground 2.
#[cfg(all(target_os = "ios", not(target_abi = "sim"), not(target_abi = "macabi")))]
const _: () = assert!(matches!(THIS_BUILD, System::IosDevice));

/// What the system says of a directory's owner, for [`keeps_this_process_out`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    /// The directory belongs to another account than the one this process runs as.
    Another,
    /// The directory belongs to this account, or the system did not say.
    NotAnother,
}

/// How the flush itself failed, for [`keeps_this_process_out`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flush {
    /// The system refused the flush with EPERM.
    NotPermitted,
    /// The flush failed in another way: another refusal, an input or output error, a filesystem
    /// that cannot flush a directory.
    FailedOtherwise,
}

/// What the system answers when asked whether this process may write to a directory, for
/// [`keeps_this_process_out`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteTest {
    /// This process may write to the directory.
    Succeeds,
    /// EPERM: a policy of the system, a sandbox on Darwin, or a file flag, refuses this process.
    NotPermitted,
    /// EACCES or EROFS: the directory's permissions, or a read-only filesystem, refuse this
    /// process.
    Denied,
    /// The test failed for another reason, which is no proof that writing is forbidden.
    FailsOtherwise,
}

/// What this build is, for [`keeps_this_process_out`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum System {
    /// A build for an iOS device: see [`BUILT_FOR_AN_IOS_DEVICE`].
    IosDevice,
    /// Any other build.
    Other,
}

/// Where a directory lies against this process's home, for [`keeps_this_process_out`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Home {
    /// The directory is above the home, and not the home itself.
    StrictAncestor,
    /// The directory is the home, or inside it, or elsewhere, or the home is not known.
    NotStrictAncestor,
}

/// Reads whether `error`, the failure of a flush, was the system's EPERM, by its raw error number.
/// The kind of an error holds EACCES as well, and an error that came from no system call has no
/// number.
#[cfg(unix)]
fn flush_failure(error: &std::io::Error) -> Flush {
    if error.raw_os_error() == Some(rustix::io::Errno::PERM.raw_os_error()) {
        Flush::NotPermitted
    } else {
        Flush::FailedOtherwise
    }
}

/// Where `directory` lies against `home`, this process's home: [`Home::StrictAncestor`] only where
/// the home is known and `directory` is above it. No home is never above.
#[cfg(unix)]
fn home_of(directory: &Path, home: Option<&Path>) -> Home {
    match home {
        Some(home) if is_strict_ancestor(directory, home) => Home::StrictAncestor,
        _ => Home::NotStrictAncestor,
    }
}

/// This process's home, `HOME` made real, kept for the process once it has been made. Where
/// `HOME` is not set, or cannot be made real, there is no home for this attempt and the next
/// attempt tries again: a failure is not kept.
#[cfg(unix)]
fn real_home() -> Option<&'static Path> {
    static HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

    if let Some(home) = HOME.get() {
        return Some(home);
    }
    let real = made_real(std::env::var_os("HOME"))?;
    Some(HOME.get_or_init(|| real))
}

/// `home` made real: every link in it followed. `None` where it is not set or cannot be made real.
#[cfg(unix)]
fn made_real(home: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    std::fs::canonicalize(home?).ok()
}

/// Whether `directory` is above `home`, by path components, and is not `home` itself.
#[cfg(unix)]
fn is_strict_ancestor(directory: &Path, home: &Path) -> bool {
    directory != home && home.starts_with(directory)
}

/// Whether the system keeps this process out of a directory, so that the failed flush of it may be
/// passed over: the two grounds of [`may_pass_over`], as a decision on what was asked and found
/// and nothing else. A further ground is one more term here, with the input it needs.
#[cfg(unix)]
const fn keeps_this_process_out(
    owner: Owner,
    flush: Flush,
    write_test: WriteTest,
    system: System,
    home: Home,
) -> bool {
    let another_accounts = matches!((owner, write_test), (Owner::Another, WriteTest::Denied));
    let above_the_home = matches!(
        (system, flush, home),
        (System::IosDevice, Flush::NotPermitted, Home::StrictAncestor)
    );
    another_accounts || above_the_home
}

/// Whether the refusal `error` of the flush of `directory`, a directory on the way to a store's
/// directory, may be passed over: on Windows the flush asks its handle for the right to add a name
/// and nothing more, so a refusal says this account may not add one, whatever the directory is.
#[cfg(windows)]
#[must_use]
pub fn may_pass_over(_directory: &Path, error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
}

/// How long [`retry_while_held`] goes on trying a rename again while another program holds a file
/// it needs, counted on a monotonic clock from the first attempt.
///
/// On a Windows machine where Defender's real-time protection reads each new file, 111 of 113
/// refused replacements of a file that had just been given its name by a link were let through
/// within 1.4 seconds of the first refusal, and 2 were still refused a minute later; files given
/// their names by a rename were not seen held at all. This bound covers the first kind several
/// times over. No bound covers the second, which is why a new file is given its name by
/// [`publish_without_replacing`], not by a link.
pub const HELD_RENAME_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs `rename`, which puts a file or a directory in place under its name, and on Windows runs it
/// again while another program holds what it renames or what it replaces.
///
/// Windows refuses a rename with ERROR_SHARING_VIOLATION while another handle holds the file being
/// renamed without sharing its deletion, and with ERROR_ACCESS_DENIED while one holds the file it
/// replaces that way, or anything below a directory being renamed. A program that reads each file
/// as it is written, a scanner above all, holds a new file so for a moment. Those two refusals are
/// tried again after a pause that doubles from 2 ms up to 200 ms and never runs past the deadline,
/// until the rename succeeds, fails any other way, or [`HELD_RENAME_BOUND`] has passed since the
/// first attempt. No attempt starts once it has passed: the last refusal is returned unchanged, so
/// the caller reports it as it always did and nothing was renamed. An access-control list that denies the rename answers
/// ERROR_ACCESS_DENIED too, and waiting changes nothing about it: it is reported once the bound has
/// passed. The bound limits the waiting between attempts, not how long one attempt takes or when
/// the operating system next runs this thread.
///
/// Elsewhere `rename` runs once and its answer is returned: macOS and Linux rename a file however
/// another program holds it.
///
/// What the destination is may change while this waits. A caller that checks something about it
/// just before its rename checks it again inside `rename`, before every attempt.
///
/// # Errors
///
/// Returns `rename`'s error: the last refusal once the bound has passed, and any other error at
/// once.
pub fn retry_while_held(rename: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    retry_while_held_until(std::time::Instant::now() + HELD_RENAME_BOUND, rename)
}

/// [`retry_while_held`] until a deadline the caller took, for a caller whose rename is one part of
/// an operation whose waits all share one bound.
///
/// Such a caller takes its deadline as the operation starts, one [`HELD_RENAME_BOUND`] away, and
/// what it waits for before the rename, a lock among it, spends the same bound. The deadline bounds
/// the waiting and the attempts made again, not how long one attempt or the rest of the operation
/// takes. The first attempt is made whenever this is called, even once the deadline has passed,
/// because a rename nothing holds is made at once; no later attempt starts after the deadline.
///
/// # Errors
///
/// As [`retry_while_held`], with the deadline in place of the bound.
pub fn retry_while_held_until(
    deadline: std::time::Instant,
    mut rename: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};

        let held = |error: &std::io::Error| {
            error.raw_os_error().is_some_and(|code| {
                code == ERROR_SHARING_VIOLATION.cast_signed()
                    || code == ERROR_ACCESS_DENIED.cast_signed()
            })
        };
        let mut pause = Duration::from_millis(2);
        loop {
            let refused = match rename() {
                Err(error) if held(&error) => error,
                answer => return answer,
            };
            #[cfg(feature = "testing")]
            testing::held_refusal();
            let left = deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                std::thread::sleep(pause.min(left));
            }
            // A pause cut short at the deadline ends past it: no attempt starts once it has passed.
            if Instant::now() >= deadline {
                return Err(refused);
            }
            pause = pause.saturating_mul(2).min(Duration::from_millis(200));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = deadline;
        rename()
    }
}

/// Gives the complete file `from` the name `to`, unless something is named `to` already: a first
/// publication, which never replaces what another writer published first.
///
/// On Windows this is a rename that does not replace. On Android it is a rename that does not
/// replace either, `renameat2` with `RENAME_NOREPLACE`, because the security policy there refuses a
/// hard link inside an application's own directory; the kernel has taken the flag since Linux 3.15
/// and checks the name and moves the file as one step, and the platform's application filter
/// allows the call from Android 10, though its C library has a wrapper only from Android 11. A
/// filesystem that does not take the flag refuses the call, which is reported as it is, as a FAT
/// volume is on a desktop. Elsewhere it is a link, which does the same: `from` keeps its name too
/// until the caller removes it.
///
/// A link made on Windows leaves a file that the system can hold, where a scanner such as Defender
/// reads it, for a minute and more (see [`HELD_RENAME_BOUND`]), and a rename over it is refused all
/// that time; so a new file there is given its name by a rename. On Windows and Android `from` no
/// longer names anything once this succeeds. Windows is given each name as the standard library's
/// own file calls give it: a name that holds a NUL is refused, and one past the old limit of 260
/// characters is made absolute and given the prefix that lifts the limit.
///
/// # Errors
///
/// Returns an error of kind [`std::io::ErrorKind::AlreadyExists`] when something is named `to`,
/// of kind [`std::io::ErrorKind::InvalidInput`] when a name holds a NUL (and, on Android, when the
/// filesystem does not take the flag), and the operating system's error when the name cannot be
/// given otherwise.
pub fn publish_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        self::windows::move_without_replacing(from, to)
    }
    #[cfg(target_os = "android")]
    {
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            from,
            rustix::fs::CWD,
            to,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from)
    }
    #[cfg(not(any(windows, target_os = "android")))]
    {
        std::fs::hard_link(from, to)
    }
}

/// `path` as a native call reads a name: wide and NUL-terminated, the way the standard library
/// gives a name to its own file calls.
///
/// A name that holds a NUL is refused, because the call would read it only as far as the NUL,
/// which can name another file. A name already verbatim (`\\?\` or `\??\`) goes as it is.
/// Any other name is made absolute; one that reaches the old limit is then given the verbatim
/// prefix that lifts it: `C:\` becomes `\\?\C:\`, `\\server\share` becomes
/// `\\?\UNC\server\share`, and a device name `\\.\` becomes `\\?\`.
///
/// # Errors
///
/// Returns an error of kind [`std::io::ErrorKind::InvalidInput`] for a name that holds a NUL
/// or is empty.
#[cfg(windows)]
pub fn native_name(path: &std::path::Path) -> std::io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt as _;

    /// The length from which the standard library prefixes a name: some calls stop at 248
    /// characters, short of the 260 of the old limit.
    const LEGACY_MAX_PATH: usize = 248;
    /// `\`, `?`, `.`, `:`, and the letters of `UNC`, as UTF-16.
    const SEP: u16 = 0x5C;
    const QUERY: u16 = 0x3F;
    const DOT: u16 = 0x2E;
    const COLON: u16 = 0x3A;
    const UNC: [u16; 3] = [0x55, 0x4E, 0x43];

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} holds a NUL", path.display()),
        ));
    }
    let verbatim = |name: &[u16]| {
        name.starts_with(&[SEP, SEP, QUERY, SEP]) || name.starts_with(&[SEP, QUERY, QUERY, SEP])
    };
    let mut native = if verbatim(&wide) {
        wide
    } else {
        let absolute: Vec<u16> = std::path::absolute(path)?
            .as_os_str()
            .encode_wide()
            .collect();
        if absolute.len() + 1 < LEGACY_MAX_PATH || verbatim(&absolute) {
            absolute
        } else {
            let prefix = [SEP, SEP, QUERY, SEP];
            match absolute.as_slice() {
                [_, COLON, SEP, ..] => prefix.iter().chain(&absolute).copied().collect(),
                [SEP, SEP, DOT, SEP, rest @ ..] => prefix.iter().chain(rest).copied().collect(),
                [SEP, SEP, rest @ ..] => prefix
                    .iter()
                    .chain(&UNC)
                    .chain(&[SEP])
                    .chain(rest)
                    .copied()
                    .collect(),
                _ => absolute,
            }
        }
    };
    native.push(0);
    Ok(native)
}

/// What the tests of a store that flushes through this crate use to reach what a test cannot reach
/// from outside: a held rename, after an attempt was refused because another program holds what it
/// needs and before the next, and a directory flush that fails after the name it follows has been
/// given.
///
/// Compiled only with this crate's `testing` feature, which a store enables for its own tests and
/// never in a build it ships.
#[cfg(feature = "testing")]
pub mod testing {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    /// What a test does after one of its renames was refused as held.
    type Hook = Box<dyn FnMut()>;

    std::thread_local! {
        /// The hook the test running on this thread set, if any.
        static AFTER_HELD_REFUSAL: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Runs `hook` on this thread each time a rename that [`super::retry_while_held`] makes is
    /// refused because another program holds what it needs, before the rename is tried again,
    /// until the returned guard is dropped. A rename runs on its caller's thread, so a test's
    /// hook sees only its own renames.
    #[must_use = "the hook is removed when the guard is dropped"]
    pub fn after_held_refusal(hook: impl FnMut() + 'static) -> AfterHeldRefusal {
        AFTER_HELD_REFUSAL.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        AfterHeldRefusal(())
    }

    /// Removes the hook [`after_held_refusal`] set, when it is dropped.
    #[derive(Debug)]
    pub struct AfterHeldRefusal(());

    /// The directories whose flush a test has made fail.
    static REFUSED_FLUSHES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    /// Makes every [`super::flush_directory`] of `directory`, spelled as it is flushed, fail with
    /// an error until the returned guard is dropped.
    ///
    /// A store's own write that renames a file into place and then flushes the directory fails
    /// after the name was given, which no mode or ownership of the directory can show on every
    /// platform and for every user. The failure holds for whichever thread flushes the directory,
    /// and for that directory only, so tests that run together do not see each other's.
    #[must_use = "the flushes are allowed again when the guard is dropped"]
    pub fn refuse_flushes_of(directory: impl Into<PathBuf>) -> RefusedFlushes {
        let directory = directory.into();
        REFUSED_FLUSHES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(directory.clone());
        RefusedFlushes(directory)
    }

    /// Allows the flushes [`refuse_flushes_of`] made fail, when it is dropped.
    #[derive(Debug)]
    pub struct RefusedFlushes(PathBuf);

    impl Drop for RefusedFlushes {
        fn drop(&mut self) {
            let mut refused = REFUSED_FLUSHES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(at) = refused.iter().position(|held| *held == self.0) {
                refused.remove(at);
            }
        }
    }

    /// Whether a test has made the flush of `directory` fail.
    pub(crate) fn refuses_flushes_of(directory: &Path) -> bool {
        REFUSED_FLUSHES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|refused| refused == directory)
    }

    impl Drop for AfterHeldRefusal {
        fn drop(&mut self) {
            AFTER_HELD_REFUSAL.with(|slot| *slot.borrow_mut() = None);
        }
    }

    /// Runs the hook the test on this thread set, if any. It is taken out while it runs, so a
    /// rename it makes itself does not run it again.
    #[cfg(windows)]
    pub(crate) fn held_refusal() {
        let taken = AFTER_HELD_REFUSAL.with(|slot| slot.borrow_mut().take());
        if let Some(mut hook) = taken {
            hook();
            AFTER_HELD_REFUSAL.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            });
        }
    }
}

/// Flushes one directory through a handle that holds `right` and nothing more.
///
/// `FlushFileBuffers`, which is what synchronising a handle calls, flushes only through a handle
/// that may write. The handle asks for the one right the change being flushed used and no more:
/// more could be refused, and it could collide with another program's handle on the same
/// directory.
#[cfg(windows)]
fn flush_through(directory: &Path, right: u32) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt as _;

    std::fs::OpenOptions::new()
        .access_mode(right)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS)
        .open(directory)?
        .sync_all()
}

/// Flushes a directory this process holds open, after a name inside it was created, replaced or
/// removed, so the change survives a crash.
///
/// [`flush_directory`] for a store that reaches its directories through handles it holds and never
/// through their names again. The directory is opened a second time relative to the handle, so the
/// directory flushed is the one the handle holds even where its name has since been renamed or put
/// somewhere else. On Unix the second descriptor is opened for reading, because the handle may be a
/// reference to the directory rather than a file description, which is what Linux gives for an
/// `O_PATH` open and refuses to flush, and it is synchronised as [`flush_directory`] synchronises
/// the directory it opens by name: on macOS that asks the drive to write out what it holds, not only
/// the kernel. On Windows the second handle holds only the right `kind` names, as
/// [`flush_directory`]'s does, and the flush is asked of the operating system through it.
///
/// # Errors
///
/// Returns the operating system's error when the directory cannot be opened again or flushed.
#[cfg(unix)]
pub fn flush_held_directory(
    directory: &impl std::os::fd::AsFd,
    kind: NameKind,
) -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags};

    let _ = kind;
    // `.` is the directory the handle holds, whatever name reaches it by now.
    let flushable = rustix::fs::openat(
        directory.as_fd(),
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    std::fs::File::from(flushable).sync_all()
}

/// Flushes a directory this process holds open, after a name inside it was created, replaced or
/// removed, so the change survives a crash.
///
/// [`flush_directory`] for a store that reaches its directories through handles it holds and never
/// through their names again. The directory is opened a second time relative to the handle, so the
/// directory flushed is the one the handle holds even where its name has since been renamed or put
/// somewhere else. On Unix the second descriptor is opened for reading, because the handle may be a
/// reference to the directory rather than a file description, which is what Linux gives for an
/// `O_PATH` open and refuses to flush. On Windows the second handle holds only the right `kind`
/// names, as [`flush_directory`]'s does, and the flush is asked of the operating system through it.
///
/// # Errors
///
/// Returns the operating system's error when the directory cannot be opened again or flushed.
#[cfg(windows)]
pub fn flush_held_directory(
    directory: &impl std::os::windows::io::AsHandle,
    kind: NameKind,
) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY};

    flush_held_through(
        directory.as_handle(),
        match kind {
            NameKind::File => FILE_ADD_FILE,
            NameKind::Directory => FILE_ADD_SUBDIRECTORY,
        },
    )
}

/// Flushes the directory a handle holds through a second handle, opened from it, that holds
/// `right` and nothing more.
///
/// [`flush_through`] for a held directory: the flush is asked of the operating system through the
/// second handle, which it grants only where that handle may write.
#[cfg(windows)]
fn flush_held_through(
    directory: std::os::windows::io::BorrowedHandle<'_>,
    right: u32,
) -> std::io::Result<()> {
    self::windows::reopen_directory(directory, right)?.sync_all()
}

/// The two calls this crate makes that have no safe form: opening a held directory again, and a
/// rename that does not replace.
#[cfg(windows)]
mod windows {
    #![expect(
        unsafe_code,
        reason = "opening a directory relative to a handle, and a rename that does not replace, are \
                  native calls, which have no safe interface"
    )]

    use std::os::windows::io::{AsRawHandle as _, BorrowedHandle};

    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::NtOpenFile;
    use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, STATUS_SUCCESS, UNICODE_STRING};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    /// Opens the directory an open handle holds a second time, relative to that handle, holding
    /// `right`.
    ///
    /// The name opened is empty, which the kernel reads as the object the handle holds, so no name
    /// is resolved and the new handle is on that directory wherever its name has gone since. The
    /// operating system checks `right` against the directory's list as it does for an open by name,
    /// and asks for the same backup intent [`super::flush_directory`]'s own open carries. The
    /// Win32 call for a reopen is not used: it refuses a directory whatever right it is asked for.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the directory cannot be opened with that right.
    pub(super) fn reopen_directory(
        directory: BorrowedHandle<'_>,
        right: u32,
    ) -> std::io::Result<std::fs::File> {
        use std::os::windows::io::FromRawHandle as _;
        use windows_sys::Wdk::Storage::FileSystem::{
            FILE_DIRECTORY_FILE, FILE_OPEN_FOR_BACKUP_INTENT, FILE_SYNCHRONOUS_IO_NONALERT,
        };
        use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE};

        // A name of no characters. The buffer is live and never read, because the length is zero.
        let mut nothing = [0_u16; 1];
        let object_name = UNICODE_STRING {
            Length: 0,
            MaximumLength: 0,
            Buffer: nothing.as_mut_ptr(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: u32::try_from(std::mem::size_of::<OBJECT_ATTRIBUTES>()).unwrap_or(0),
            RootDirectory: directory.as_raw_handle(),
            ObjectName: &raw const object_name,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let mut handle: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
        let mut status_block: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: `handle` and `status_block` are live out parameters; `attributes` points at
        // `object_name`, whose buffer is `nothing`, and all three are locals that live to the end
        // of this function, past the call. `directory` is a handle borrowed for this call and used
        // as the object the empty name resolves to. The options open an existing directory only,
        // so the call creates nothing.
        let status = unsafe {
            NtOpenFile(
                &raw mut handle,
                right | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
                &raw const attributes,
                &raw mut status_block,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT,
            )
        };
        if status == STATUS_SUCCESS {
            // SAFETY: the call above filled `handle` with a handle this owns and closes once.
            return Ok(unsafe { std::fs::File::from_raw_handle(handle.cast()) });
        }
        // SAFETY: the status is the one the call returned; this only maps it to a Win32 code.
        let code = unsafe { RtlNtStatusToDosError(status) };
        Err(std::io::Error::from_raw_os_error(code.cast_signed()))
    }

    /// Renames `from` to `to` unless something is named `to`: `MoveFileExW` without the flag that
    /// lets it replace, which answers ERROR_ALREADY_EXISTS then. The standard library's rename
    /// always replaces.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when the rename is refused.
    pub(super) fn move_without_replacing(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

        let (from, to) = (super::native_name(from)?, super::native_name(to)?);
        // SAFETY: both names are NUL-terminated wide strings with no NUL before their end, and they
        // live past the call, which reads them and keeps neither. With no flags the call moves a
        // name on one volume and never replaces one.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A child process that starts holds a copy of every open descriptor of this test program from
    /// its creation until its `exec`, which closes them because the standard library opens files
    /// close-on-exec, and a lock belongs to the open file description, so a drop frees it only
    /// when the last copy has gone. Every start of a child takes the write side over `spawn`
    /// alone, which returns once the `exec` has happened or has failed, and a case that asserts
    /// that a drop frees a lock takes the read side for its whole body, so that no child holds a
    /// copy of that case's descriptors while it asserts.
    pub(crate) static CHILD_STARTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

    /// Starts the child that `command` describes, with the write side of [`CHILD_STARTS`] held
    /// over `spawn` alone.
    #[cfg(unix)]
    fn started(command: &mut std::process::Command) -> std::io::Result<std::process::Child> {
        let _starting = CHILD_STARTS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        command.spawn()
    }

    /// A directory of this test's own under the system's temporary directory, removed when the
    /// test ends however it ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};

            static NEXT: AtomicU32 = AtomicU32::new(0);
            let unique = format!(
                "kr-flush-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir(&path).expect("a directory of this test's own");
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A failure to flush a directory is passed over for another account's directory that this
    /// account may not write to, whatever the failure was, EPERM included: the root belongs to the
    /// system account, which a test run as that account cannot tell. A directory of this account's
    /// own, one that cannot be looked at, and one that this account may write to are reported,
    /// whatever the failure was, where none of them is above the home: the scratch directories here
    /// are new, so no home lies below them.
    #[cfg(unix)]
    #[test]
    fn only_a_failure_of_a_directory_this_account_may_not_add_to_is_passed_over() {
        use std::os::unix::fs::MetadataExt as _;

        let system = Path::new("/");
        let root = std::fs::metadata(system).expect("the root");
        if root.uid() == rustix::process::getuid().as_raw()
            || rustix::fs::access(system, rustix::fs::Access::WRITE_OK).is_ok()
        {
            return;
        }
        let refused = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let unflushable = std::io::Error::from(std::io::ErrorKind::InvalidInput);
        let not_permitted =
            std::io::Error::from_raw_os_error(rustix::io::Errno::PERM.raw_os_error());
        let failures = [&refused, &unflushable, &not_permitted];
        for failure in failures {
            assert!(
                may_pass_over(system, failure),
                "the system's own directory, {failure}"
            );
        }
        let own = Scratch::new("pass-over");
        for failure in failures {
            assert!(
                !may_pass_over(&own.0, failure),
                "a directory of this account's own, {failure}"
            );
        }
        for failure in failures {
            assert!(
                !may_pass_over(&own.0.join("missing"), failure),
                "a directory that cannot be looked at, {failure}"
            );
        }
        // Another account's directory that this account may write to holds names it made, as the
        // shared temporary directory does where it exists: a failure there is reported.
        let shared = Path::new("/tmp");
        if std::fs::metadata(shared)
            .is_ok_and(|metadata| metadata.uid() != rustix::process::getuid().as_raw())
            && rustix::fs::access(shared, rustix::fs::Access::WRITE_OK).is_ok()
        {
            for failure in failures {
                assert!(
                    !may_pass_over(shared, failure),
                    "another account's directory this account may write to, {failure}"
                );
            }
        }
    }

    /// What [`keeps_this_process_out`] answers for one write test on `system`, with the directory
    /// at `home`, for four cases in turn: a directory that is not another account's, then one
    /// that is, each with a flush that the system refused with EPERM and with one that failed
    /// another way.
    #[cfg(unix)]
    fn answers_on(system: System, home: Home, write_test: WriteTest) -> [bool; 4] {
        [
            (Owner::NotAnother, Flush::NotPermitted),
            (Owner::NotAnother, Flush::FailedOtherwise),
            (Owner::Another, Flush::NotPermitted),
            (Owner::Another, Flush::FailedOtherwise),
        ]
        .map(|(owner, flush)| keeps_this_process_out(owner, flush, write_test, system, home))
    }

    /// What [`keeps_this_process_out`] answers for one write test off a device, with the directory
    /// not above the home, where ground 2 has nothing to decide.
    #[cfg(unix)]
    fn answers_for(write_test: WriteTest) -> [bool; 4] {
        answers_on(System::Other, Home::NotStrictAncestor, write_test)
    }

    /// Where the directory lies against the home: above it, or not.
    #[cfg(unix)]
    const HOMES: [Home; 2] = [Home::StrictAncestor, Home::NotStrictAncestor];

    /// Off a device, a directory this process may write to is never passed over, whoever owns it,
    /// however its flush failed and wherever it lies against the home: the names in it may be this
    /// process's own.
    #[cfg(unix)]
    #[test]
    fn a_directory_this_process_may_write_to_is_never_passed_over_off_a_device() {
        for home in HOMES {
            assert_eq!(
                answers_on(System::Other, home, WriteTest::Succeeds),
                [false, false, false, false],
                "{home:?}"
            );
        }
    }

    /// Off a device, a flush that the system refused with EPERM, beside a write test that fails
    /// with EPERM, is reported, whoever owns the directory and above the home or not: a refusal of
    /// the directory itself does not show that this process cannot add a name to it, and there is
    /// no second ground there.
    #[cfg(unix)]
    #[test]
    fn eperm_beside_eperm_is_reported_off_a_device_above_the_home_or_not() {
        for owner in [Owner::NotAnother, Owner::Another] {
            for home in HOMES {
                assert!(
                    !keeps_this_process_out(
                        owner,
                        Flush::NotPermitted,
                        WriteTest::NotPermitted,
                        System::Other,
                        home
                    ),
                    "{owner:?} {home:?}"
                );
            }
        }
    }

    /// A write test that fails with EPERM beside a flush that failed by an input or output error
    /// is reported, whoever owns the directory, on every build and wherever the directory lies
    /// against the home: a file flag that locks a directory answers EPERM to the write test, the
    /// directory still opens, and this process may have made names in it before it was locked.
    #[cfg(unix)]
    #[test]
    fn an_eperm_write_test_beside_a_flush_that_failed_another_way_is_reported() {
        for owner in [Owner::NotAnother, Owner::Another] {
            for system in [System::Other, System::IosDevice] {
                for home in HOMES {
                    assert!(
                        !keeps_this_process_out(
                            owner,
                            Flush::FailedOtherwise,
                            WriteTest::NotPermitted,
                            system,
                            home
                        ),
                        "{owner:?} {system:?} {home:?}"
                    );
                }
            }
        }
    }

    /// A refusal by permissions or by a read-only filesystem (EACCES or EROFS) is passed over for
    /// another account's directory, whatever the flush's error was and wherever the directory lies
    /// against the home, but not off a device for a directory that is not another account's: the
    /// owner can change the mode of its own directory, and the names in it are its own.
    #[cfg(unix)]
    #[test]
    fn a_refusal_by_permissions_is_passed_over_only_for_another_accounts_directory() {
        for home in HOMES {
            assert_eq!(
                answers_on(System::Other, home, WriteTest::Denied),
                [false, false, true, true],
                "{home:?}"
            );
        }
    }

    /// A write test that fails for another reason proves nothing about writing, so off a device it
    /// passes over no directory, whoever owns it, however its flush failed and wherever it lies
    /// against the home.
    #[cfg(unix)]
    #[test]
    fn a_write_test_that_fails_otherwise_never_passes_a_directory_over_off_a_device() {
        for home in HOMES {
            assert_eq!(
                answers_on(System::Other, home, WriteTest::FailsOtherwise),
                [false, false, false, false],
                "{home:?}"
            );
        }
    }

    /// Every answer of the write test, for the cases of ground 2 on a device.
    #[cfg(unix)]
    const WRITE_TESTS: [WriteTest; 4] = [
        WriteTest::Succeeds,
        WriteTest::NotPermitted,
        WriteTest::Denied,
        WriteTest::FailsOtherwise,
    ];

    /// On a build for an iOS device, a directory above the home whose flush the system refused with
    /// EPERM is passed over whatever the write test says and whoever owns it: what the write test
    /// answers there is the system's to change.
    #[cfg(unix)]
    #[test]
    fn an_ios_device_passes_over_an_ancestor_of_the_home_whose_flush_was_refused_with_eperm() {
        for write_test in WRITE_TESTS {
            let answers = answers_on(System::IosDevice, Home::StrictAncestor, write_test);
            assert_eq!([answers[0], answers[2]], [true, true], "{write_test:?}");
        }
    }

    /// On a build for an iOS device, the first ground still decides above the home where the flush
    /// failed another way than with EPERM: the directory of another account that this account may
    /// not write to is passed over, and no other is, as off a device.
    #[cfg(unix)]
    #[test]
    fn the_first_ground_still_decides_above_the_home_on_an_ios_device_where_the_flush_failed_otherwise()
     {
        for write_test in WRITE_TESTS {
            let device = answers_on(System::IosDevice, Home::StrictAncestor, write_test);
            let other = answers_for(write_test);
            assert_eq!(
                [device[1], device[3]],
                [other[1], other[3]],
                "{write_test:?}"
            );
        }
        assert!(
            answers_on(System::IosDevice, Home::StrictAncestor, WriteTest::Denied)[3],
            "another account's directory, refused by its permissions"
        );
    }

    /// Off a device, above the home, the first ground alone decides, whatever the write test
    /// answers and however the flush failed, as where the directory is not above the home: only
    /// the directory of another account that the permissions refuse is passed over.
    #[cfg(unix)]
    #[test]
    fn off_a_device_above_the_home_the_first_ground_alone_decides() {
        for write_test in WRITE_TESTS {
            let refused = write_test == WriteTest::Denied;
            let answers = answers_on(System::Other, Home::StrictAncestor, write_test);
            assert_eq!(answers, [false, false, refused, refused], "{write_test:?}");
            assert_eq!(answers, answers_for(write_test), "{write_test:?}");
        }
    }

    /// On a build for an iOS device, the home itself, a folder in it and a directory elsewhere, or
    /// a home that is not known, are reported where the flush was refused with EPERM, whatever the
    /// write test says, unless another account owns the directory and its permissions refuse this
    /// process: the second ground never reaches them, and the names in them may be this process's
    /// own.
    #[cfg(unix)]
    #[test]
    fn a_directory_inside_the_home_is_reported_on_an_ios_device() {
        for write_test in WRITE_TESTS {
            assert!(
                !keeps_this_process_out(
                    Owner::NotAnother,
                    Flush::NotPermitted,
                    write_test,
                    System::IosDevice,
                    Home::NotStrictAncestor
                ),
                "{write_test:?}"
            );
        }
    }

    /// The first ground decides the same on a build for an iOS device as everywhere, where the
    /// directory is not above the home.
    #[cfg(unix)]
    #[test]
    fn on_an_ios_device_the_first_ground_alone_decides_what_is_not_above_the_home() {
        for write_test in WRITE_TESTS {
            assert_eq!(
                answers_on(System::IosDevice, Home::NotStrictAncestor, write_test),
                answers_for(write_test),
                "{write_test:?}"
            );
        }
    }

    /// All 64 combinations of the five answers against the rule written a second way, as the list
    /// of the 15 cells that are passed over: another account's directory refused by its
    /// permissions, whatever else (8 cells); and, on a build for an iOS device, a directory above
    /// the home whose flush was refused with EPERM, beside any write test (8 cells, one of them
    /// also in the first group). No other cell is.
    #[cfg(unix)]
    #[test]
    fn exactly_the_listed_cells_of_the_whole_table_are_passed_over() {
        use Flush as F;
        use Home as H;
        use Owner as O;
        use System as S;
        use WriteTest as W;

        let passed_over = [
            (
                O::Another,
                F::NotPermitted,
                W::Denied,
                S::Other,
                H::NotStrictAncestor,
            ),
            (
                O::Another,
                F::NotPermitted,
                W::Denied,
                S::Other,
                H::StrictAncestor,
            ),
            (
                O::Another,
                F::NotPermitted,
                W::Denied,
                S::IosDevice,
                H::NotStrictAncestor,
            ),
            (
                O::Another,
                F::NotPermitted,
                W::Denied,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::Another,
                F::FailedOtherwise,
                W::Denied,
                S::Other,
                H::NotStrictAncestor,
            ),
            (
                O::Another,
                F::FailedOtherwise,
                W::Denied,
                S::Other,
                H::StrictAncestor,
            ),
            (
                O::Another,
                F::FailedOtherwise,
                W::Denied,
                S::IosDevice,
                H::NotStrictAncestor,
            ),
            (
                O::Another,
                F::FailedOtherwise,
                W::Denied,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::NotAnother,
                F::NotPermitted,
                W::Succeeds,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::NotAnother,
                F::NotPermitted,
                W::NotPermitted,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::NotAnother,
                F::NotPermitted,
                W::Denied,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::NotAnother,
                F::NotPermitted,
                W::FailsOtherwise,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::Another,
                F::NotPermitted,
                W::Succeeds,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::Another,
                F::NotPermitted,
                W::NotPermitted,
                S::IosDevice,
                H::StrictAncestor,
            ),
            (
                O::Another,
                F::NotPermitted,
                W::FailsOtherwise,
                S::IosDevice,
                H::StrictAncestor,
            ),
        ];
        let mut cells = 0;
        let mut answered_yes = 0;
        for owner in [O::NotAnother, O::Another] {
            for flush in [F::NotPermitted, F::FailedOtherwise] {
                for write_test in WRITE_TESTS {
                    for system in [S::Other, S::IosDevice] {
                        for home in HOMES {
                            let cell = (owner, flush, write_test, system, home);
                            let answer =
                                keeps_this_process_out(owner, flush, write_test, system, home);
                            assert_eq!(answer, passed_over.contains(&cell), "{cell:?}");
                            cells += 1;
                            answered_yes += usize::from(answer);
                        }
                    }
                }
            }
        }
        assert_eq!(cells, 64);
        assert_eq!(passed_over.len(), 15);
        assert_eq!(answered_yes, 15, "a cell listed twice, or a cell missing");
    }

    /// A home that is not known is never above a directory; a known home is above the directories
    /// on the way down to it, and not above itself or what lies elsewhere.
    #[cfg(unix)]
    #[test]
    fn a_home_that_is_not_known_is_never_above_and_a_known_one_is_above_its_ancestors() {
        assert_eq!(home_of(Path::new("/a"), None), Home::NotStrictAncestor);
        assert_eq!(
            home_of(Path::new("/a"), Some(Path::new("/a/b"))),
            Home::StrictAncestor
        );
        assert_eq!(
            home_of(Path::new("/a/b"), Some(Path::new("/a/b"))),
            Home::NotStrictAncestor
        );
        assert_eq!(
            home_of(Path::new("/x"), Some(Path::new("/a/b"))),
            Home::NotStrictAncestor
        );
    }

    /// Where a child of the home cases finds what it is asked.
    #[cfg(unix)]
    const CHILD_MODE: &str = "KR_FLUSH_HOME_CHILD_MODE";

    /// The directories that a child of the home cases flushes, joined as a search path is.
    #[cfg(unix)]
    const CHILD_DIRECTORIES: &str = "KR_FLUSH_HOME_CHILD_DIRECTORIES";

    /// Run by the home cases in a child process of this test program, which has the `HOME` that its
    /// parent gave it and the process-wide memory of `real_home` to itself. In the mode `sequence`
    /// it asks `real_home` three times, and makes the directory `HOME` names between the first call
    /// and the second, and takes it away again before the third. Otherwise it flushes each
    /// directory of its list with this crate's own flush and prints, for each, a `flush` line that
    /// says whether that real flush failed with EPERM. It gives the whole answer, for a build for
    /// an iOS device (a `device` line) and for any other build (an `other` line), the flush's
    /// error where the flush failed with EPERM and an EPERM made here where it did not. A `public`
    /// line says what `may_pass_over` itself answers to that error, which is the answer of this
    /// test program's own build. An `io`, an `access` and a `numberless` line say what a build for
    /// an iOS device answers to an error that is not EPERM: an input or output error, EACCES, and
    /// a refusal that has no error number.
    #[cfg(unix)]
    #[test]
    #[ignore = "a child of the home cases"]
    fn home_child() {
        let Some(mode) = std::env::var_os(CHILD_MODE) else {
            return;
        };
        // On a line of its own: the harness writes the test's name on the line it starts.
        println!();
        if mode == "sequence" {
            let home = PathBuf::from(std::env::var_os("HOME").expect("a HOME"));
            println!("first {:?}", real_home());
            std::fs::create_dir(&home).expect("the directory HOME names, made now");
            println!("second {:?}", real_home());
            std::fs::remove_dir(&home).expect("the directory HOME names, taken away");
            println!("third {:?}", real_home());
            return;
        }
        let directories = std::env::var_os(CHILD_DIRECTORIES).expect("the directories");
        for directory in std::env::split_paths(&directories) {
            // The real result of the flush, by its raw number, before any answer.
            let real = flush_directory(&directory, NameKind::Directory);
            let eperm = real
                .as_ref()
                .is_err_and(|error| flush_failure(error) == Flush::NotPermitted);
            println!(
                "flush {} {}",
                directory.display(),
                if eperm { "eperm" } else { "other" }
            );
            // What the function answers to EPERM: the real error where the flush failed with it,
            // and EPERM made here where it did not. The line above says which.
            let error = match real {
                Err(error) if eperm => error,
                _ => std::io::Error::from_raw_os_error(rustix::io::Errno::PERM.raw_os_error()),
            };
            let answer = |said: bool| if said { "passed" } else { "reported" };
            for (name, system) in [("device", System::IosDevice), ("other", System::Other)] {
                let said = answer(passed_over_as(system, &directory, &error));
                println!("{name} {} {said}", directory.display());
            }
            println!(
                "public {} {}",
                directory.display(),
                answer(may_pass_over(&directory, &error))
            );
            // As a build for an iOS device, errors that are not EPERM.
            let not_eperm = [
                ("io", rustix::io::Errno::IO.raw_os_error()),
                ("access", rustix::io::Errno::ACCESS.raw_os_error()),
            ]
            .map(|(name, number)| (name, std::io::Error::from_raw_os_error(number)))
            .into_iter()
            .chain([(
                "numberless",
                std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            )]);
            for (name, error) in not_eperm {
                let said = answer(passed_over_as(System::IosDevice, &directory, &error));
                println!("{name} {} {said}", directory.display());
            }
        }
    }

    /// Runs a child of this test program with `home` as its `HOME`, under the system's sandbox
    /// where a profile is given, within a time bound, and returns the lines it printed.
    #[cfg(unix)]
    fn child_lines(
        sandbox: Option<&str>,
        home: &Path,
        mode: &str,
        directories: &[&Path],
    ) -> Vec<String> {
        let program = std::env::current_exe().expect("this test program");
        let mut command = match sandbox {
            Some(profile) => {
                let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
                command.arg("-p").arg(profile).arg(&program);
                command
            }
            None => std::process::Command::new(&program),
        };
        let mut child = started(
            command
                .args([
                    "tests::home_child",
                    "--exact",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("HOME", home)
                .env(CHILD_MODE, mode)
                .env(
                    CHILD_DIRECTORIES,
                    std::env::join_paths(directories).expect("directories without a colon"),
                )
                .stdout(std::process::Stdio::piped()),
        )
        .expect("the child started");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let status = loop {
            if let Some(status) = child.try_wait().expect("the child's state") {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                panic!("the child did not end within 120 seconds");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let mut printed = String::new();
        std::io::Read::read_to_string(
            &mut child.stdout.take().expect("the child's output"),
            &mut printed,
        )
        .expect("the child's output is text");
        assert!(status.success(), "the child ended well: {printed}");
        printed.lines().map(str::to_owned).collect()
    }

    /// Whether the child said that the real flush of `directory` failed with EPERM.
    #[cfg(target_os = "macos")]
    fn child_flush_was_eperm(lines: &[String], directory: &Path) -> bool {
        let start = format!("flush {} ", directory.display());
        lines.iter().find_map(|line| line.strip_prefix(&start)) == Some("eperm")
    }

    /// Whether the child said that `system` (`device` or `other`) passed `directory` over.
    #[cfg(unix)]
    fn child_passed(lines: &[String], system: &str, directory: &Path) -> bool {
        let start = format!("{system} {} ", directory.display());
        match lines.iter().find_map(|line| line.strip_prefix(&start)) {
            Some("passed") => true,
            Some("reported") => false,
            said => panic!(
                "the child said {said:?} of {system} {}: {lines:?}",
                directory.display()
            ),
        }
    }

    /// The home is found by its real spelling. A child whose `HOME` is spelled through a link finds
    /// that the directories above the home, as the walk spells them, are above it: a build for an
    /// iOS device passes them over, whatever the write test says, and any other build reports them.
    /// The home itself, what lies in it and what lies elsewhere are reported by both. The `public`
    /// line is the same as the `other` line, because this test program is not a build for an iOS
    /// device, and the `io`, `access` and `numberless` lines show that a build for an iOS device
    /// reports the directories above the home when the error is not EPERM.
    #[cfg(unix)]
    #[test]
    fn a_device_build_finds_a_home_spelled_through_a_link_by_its_real_spelling() {
        let scratch = Scratch::new("home-link");
        let top = std::fs::canonicalize(&scratch.0).expect("the scratch directory, made real");
        let real = top.join("real");
        let home = real.join("home");
        std::fs::create_dir_all(&home).expect("the home");
        std::os::unix::fs::symlink(&real, top.join("alias"))
            .expect("a link to what holds the home");
        let spelled = top.join("alias").join("home");
        let inside = home.join("inside");
        let elsewhere = top.join("elsewhere");
        let lines = child_lines(
            None,
            &spelled,
            "directories",
            &[&top, &real, &home, &inside, &elsewhere],
        );
        for above in [&top, &real] {
            assert!(child_passed(&lines, "device", above), "{above:?}");
        }
        for not_above in [&home, &inside, &elsewhere] {
            assert!(!child_passed(&lines, "device", not_above), "{not_above:?}");
        }
        for directory in [&top, &real, &home, &inside, &elsewhere] {
            assert!(
                !child_passed(&lines, "other", directory),
                "off a device, {directory:?}"
            );
        }
        // The public function uses the system of this build, which is not an iOS device here.
        for directory in [&top, &real, &home, &inside, &elsewhere] {
            assert_eq!(
                child_passed(&lines, "public", directory),
                child_passed(&lines, "other", directory),
                "{directory:?}"
            );
        }
        // Through the whole function, as a device build above a real home, an error that is not
        // EPERM is reported.
        for directory in [&top, &real] {
            for name in ["io", "access", "numberless"] {
                assert!(
                    !child_passed(&lines, name, directory),
                    "{name} {directory:?}"
                );
            }
        }
    }

    /// With the home elsewhere, the directories that were above the other home are reported by both
    /// builds.
    #[cfg(unix)]
    #[test]
    fn with_the_home_elsewhere_both_builds_report_the_directory() {
        let scratch = Scratch::new("home-here");
        let there = Scratch::new("home-there");
        let top = std::fs::canonicalize(&scratch.0).expect("the scratch directory, made real");
        let home = std::fs::canonicalize(&there.0).expect("the other directory, made real");
        let inside = top.join("inside");
        let lines = child_lines(None, &home, "directories", &[&top, &inside]);
        for system in ["device", "other"] {
            for directory in [&top, &inside] {
                assert!(
                    !child_passed(&lines, system, directory),
                    "{system} {directory:?}"
                );
            }
        }
    }

    /// A `HOME` that names nothing gives no home, and the next call finds it once the directory is
    /// made (a failure is not kept); after the directory is taken away, the call still answers the
    /// home that was kept. The child's own file system is the only thing that changes.
    #[cfg(unix)]
    #[test]
    fn a_home_that_is_not_found_is_looked_for_again_and_one_that_is_found_is_kept() {
        let scratch = Scratch::new("home-later");
        let later = std::fs::canonicalize(&scratch.0)
            .expect("the scratch directory, made real")
            .join("later");
        let lines = child_lines(None, &later, "sequence", &[]);
        let said = |what: &str| -> String {
            lines
                .iter()
                .find_map(|line| line.strip_prefix(what)?.strip_prefix(' '))
                .unwrap_or_else(|| panic!("the child said nothing of {what}: {lines:?}"))
                .to_owned()
        };
        assert_eq!(said("first"), "None", "a HOME that names nothing");
        assert_eq!(
            said("second"),
            format!("Some({later:?})"),
            "the directory is made"
        );
        assert_eq!(
            said("third"),
            format!("Some({later:?})"),
            "the directory is taken away"
        );
    }

    /// The profile of a sandbox that lets a program do everything except read or write the
    /// directories `refused` themselves. `None` where a path cannot be written in the profile's
    /// language without a doubt of its meaning: it is not text, or it holds a quote, a backslash or
    /// a control character.
    #[cfg(target_os = "macos")]
    fn refusing(refused: &[&Path]) -> Option<String> {
        let named = refused
            .iter()
            .map(|path| {
                let text = path.to_str().filter(|text| {
                    !text.contains(|c: char| c.is_control() || c == '"' || c == '\\')
                })?;
                Some(format!(" (literal \"{text}\")"))
            })
            .collect::<Option<String>>()?;
        Some(format!(
            "(version 1)(allow default)(deny file-read-data file-write*{named})"
        ))
    }

    /// Under the system's own sandbox, which refuses reading and writing of the first directory
    /// below the root on the scratch directory's path (`/private` on macOS) and of the scratch
    /// directory itself, the flush of each fails with the system's EPERM. A child whose `HOME` is
    /// the scratch directory's home, spelled through the links of the scratch directory's own path,
    /// finds both above the home: a build for an iOS device passes them over, any other build
    /// reports them, and the home itself and what lies in it are reported by both. With the home
    /// elsewhere, both builds report both. One probe before the first child applies a profile that
    /// refuses nothing: a sandbox inside a sandbox cannot take a profile. Where the system has no
    /// `sandbox-exec`, or it cannot apply a profile here, or the scratch directory's path cannot be
    /// written in the profile, the case says so and stands down.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sandbox_refusal_above_the_home_is_passed_over_only_by_a_device_build() {
        const CASE: &str = "a_sandbox_refusal_above_the_home_is_passed_over_only_by_a_device_build";
        if !started(std::process::Command::new("/usr/bin/sandbox-exec").args([
            "-p",
            "(version 1)(allow default)",
            "/usr/bin/true",
        ]))
        .and_then(|mut probe| probe.wait())
        .is_ok_and(|status| status.success())
        {
            println!("{CASE}: skipped, because sandbox-exec cannot apply a profile here");
            return;
        }
        let scratch = Scratch::new("home-sandbox");
        let top = std::fs::canonicalize(&scratch.0).expect("the scratch directory, made real");
        let Some(std::path::Component::Normal(first)) = top.components().nth(1) else {
            println!(
                "{CASE}: skipped, because {} has no directory of its own below the root",
                top.display()
            );
            return;
        };
        let folder = Path::new("/").join(first);
        let home = top.join("home");
        std::fs::create_dir(&home).expect("the home");
        let Some(profile) = refusing(&[&folder, &top]) else {
            println!(
                "{CASE}: skipped, because {} cannot be written in a sandbox profile",
                top.display()
            );
            return;
        };
        let spelled = scratch.0.join("home");
        let inside = home.join("inside");
        let lines = child_lines(
            Some(&profile),
            &spelled,
            "directories",
            &[&folder, &top, &home, &inside],
        );
        for refused in [&folder, &top] {
            assert!(child_passed(&lines, "device", refused), "{refused:?}");
            assert!(!child_passed(&lines, "other", refused), "{refused:?}");
        }
        // The profile refuses both folders: the real flush of each fails with EPERM, as said by
        // the child from the crate's own flush and not made here.
        for refused in [&folder, &top] {
            assert!(
                child_flush_was_eperm(&lines, refused),
                "the real flush of {refused:?} failed with EPERM: {lines:?}"
            );
        }
        // The public function uses the system of this build, which is not an iOS device here.
        for directory in [&folder, &top, &home, &inside] {
            assert_eq!(
                child_passed(&lines, "public", directory),
                child_passed(&lines, "other", directory),
                "{directory:?}"
            );
        }
        for not_above in [&home, &inside] {
            for system in ["device", "other"] {
                assert!(
                    !child_passed(&lines, system, not_above),
                    "{system} {not_above:?}"
                );
            }
        }
        let lines = child_lines(
            Some(&profile),
            Path::new("/usr"),
            "directories",
            &[&folder, &top],
        );
        for refused in [&folder, &top] {
            for system in ["device", "other"] {
                assert!(
                    !child_passed(&lines, system, refused),
                    "the home is elsewhere, {system} {refused:?}"
                );
            }
        }
        // The one line that shows the case ran in full and did not stand down.
        println!("{CASE}: completed in full");
    }

    /// A directory is above the home when the home lies below it by path components, and is not
    /// the home itself: the directories of the way down to the home, and nothing inside it.
    #[cfg(unix)]
    #[test]
    fn only_a_directory_above_the_home_by_components_is_a_strict_ancestor() {
        let home = Path::new("/a/b/c");
        for above in ["/", "/a", "/a/b"] {
            assert!(is_strict_ancestor(Path::new(above), home), "{above}");
        }
        for not_above in [
            "/a/b/c",
            "/a/b/c/",
            "/a/b/c/d",
            "/a/bc",
            "/a/b/cd",
            "/x",
            "/a/b/c/d/e",
        ] {
            assert!(
                !is_strict_ancestor(Path::new(not_above), home),
                "{not_above}"
            );
        }
        // A name that only begins with the directory's name is another name: a comparison of the
        // text of the two paths would call the first one above the second.
        for (directory, home) in [("/a/b", "/a/bc"), ("/a/b/c", "/a/b/cd")] {
            assert!(
                !is_strict_ancestor(Path::new(directory), Path::new(home)),
                "{directory} above {home}"
            );
        }
    }

    /// The home is made real, with every link in it followed, only where `HOME` is set and leads
    /// to a directory that is there.
    #[cfg(unix)]
    #[test]
    fn the_home_is_made_real_only_where_it_can_be() {
        assert_eq!(made_real(None), None, "no HOME");
        let own = Scratch::new("home");
        let real = std::fs::canonicalize(&own.0).expect("the directory as the system finds it");
        std::os::unix::fs::symlink(&real, own.0.join("link")).expect("a link to it");
        assert_eq!(
            made_real(Some(own.0.join("link").into_os_string())),
            Some(real),
            "a home behind a link"
        );
        assert_eq!(
            made_real(Some(own.0.join("missing").into_os_string())),
            None,
            "a home that is not there"
        );
    }

    /// The flush counts as refused only when its raw error number is EPERM. The kind of an error
    /// holds EACCES as well, an input or output error is not a refusal, and an error that came
    /// from no system call has no number.
    #[cfg(unix)]
    #[test]
    fn only_a_flush_the_system_refused_with_eperm_is_read_as_refused() {
        use rustix::io::Errno;

        let number = |errno: Errno| std::io::Error::from_raw_os_error(errno.raw_os_error());
        assert_eq!(flush_failure(&number(Errno::PERM)), Flush::NotPermitted);
        assert_eq!(
            number(Errno::ACCESS).kind(),
            std::io::ErrorKind::PermissionDenied,
            "the kind of an error holds EACCES too"
        );
        for errno in [Errno::ACCESS, Errno::IO, Errno::ROFS, Errno::INVAL] {
            assert_eq!(
                flush_failure(&number(errno)),
                Flush::FailedOtherwise,
                "{errno}"
            );
        }
        for failure in [
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            std::io::Error::other("a test made this flush fail"),
        ] {
            assert_eq!(flush_failure(&failure), Flush::FailedOtherwise, "{failure}");
        }
    }

    /// A directory behind one that nobody may enter cannot be looked at, but it is not passed over
    /// for that: its owner is not known to be another account, and the write test fails with
    /// EACCES. The directory that nobody may enter is this account's own, and a refusal to write
    /// to it is reported. A process that ignores permissions cannot be refused anything, so it has
    /// nothing to try.
    #[cfg(unix)]
    #[test]
    fn a_directory_behind_one_this_process_may_not_enter_is_not_passed_over_by_that_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        /// Gives a directory its mode back, so the directory above it can be removed.
        struct Reopen(PathBuf);

        impl Drop for Reopen {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
        }

        let own = Scratch::new("refused");
        let shut = own.0.join("shut");
        let behind = shut.join("behind");
        std::fs::create_dir_all(&behind).expect("a directory with another inside it");
        let _reopen = Reopen(shut.clone());
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000))
            .expect("a directory nobody may enter");
        if std::fs::metadata(&behind).is_ok() {
            return;
        }
        let refused = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let not_permitted =
            std::io::Error::from_raw_os_error(rustix::io::Errno::PERM.raw_os_error());
        for failure in [&refused, &not_permitted] {
            assert!(
                !may_pass_over(&behind, failure),
                "a directory that cannot be looked at, {failure}"
            );
            assert!(
                !may_pass_over(&shut, failure),
                "a directory of this account's own that it may not write to, {failure}"
            );
        }
    }

    /// A directory is flushed through a handle of its own for either kind of name. A flush that
    /// did nothing would pass the first two calls; one that opens the directory it flushes cannot
    /// open one that is not there.
    #[cfg(windows)]
    #[test]
    fn a_directory_is_flushed_through_a_handle_of_its_own() {
        let root = Scratch::new("own");
        flush_directory(&root.0, NameKind::File)
            .expect("a directory this account adds files to is flushed");
        flush_directory(&root.0, NameKind::Directory).expect("and one it adds directories to");
        let missing = root.0.join("missing");
        for kind in [NameKind::File, NameKind::Directory] {
            assert_eq!(
                flush_directory(&missing, kind)
                    .expect_err("nothing to flush")
                    .kind(),
                std::io::ErrorKind::NotFound,
                "{kind:?}"
            );
        }
    }

    /// The flush is asked of the operating system, which flushes only through a handle that may
    /// write and says so when it is asked through one that may not.
    #[cfg(windows)]
    #[test]
    fn the_flush_itself_is_asked_of_the_operating_system() {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
        };

        // A directory opened with nothing more than the right to read its attributes opens, as the
        // first reading shows, so what refuses in the second is the flush: a helper that opened the
        // directory and never asked for the flush would return success instead.
        let root = Scratch::new("asked");
        std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&root.0)
            .expect("the directory opens with the right to read its attributes");
        assert_eq!(
            flush_through(&root.0, FILE_READ_ATTRIBUTES)
                .expect_err("a flush through a handle that may not write")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        flush_through(&root.0, FILE_ADD_FILE)
            .expect("and through one that may add a file, the flush is made");
    }

    /// A directory held open is flushed through a descriptor opened from the one held, not through
    /// its name, and a held reference the kernel refuses to flush is flushed that way too.
    #[cfg(unix)]
    #[test]
    fn a_held_directory_is_flushed_through_a_descriptor_opened_from_it() {
        let root = Scratch::new("held");
        let named = root.0.join("held");
        std::fs::create_dir(&named).expect("a directory to hold");
        let held = std::fs::File::open(&named).expect("the directory is held open");
        flush_held_directory(&held, NameKind::File).expect("the held directory is flushed");
        let moved = root.0.join("moved");
        std::fs::rename(&named, &moved).expect("the held directory is renamed");
        flush_held_directory(&held, NameKind::File)
            .expect("the directory the handle holds is flushed wherever its name went");
        // A reference to the directory rather than a file description, which Linux refuses to
        // flush directly.
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{Mode, OFlags};

            let reference = rustix::fs::open(
                &moved,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .expect("a reference to the directory");
            assert_eq!(
                rustix::fs::fsync(&reference).expect_err("a reference is not flushed directly"),
                rustix::io::Errno::BADF
            );
            flush_held_directory(&reference, NameKind::File)
                .expect("the directory it refers to is flushed");
        }
        drop(held);
    }

    /// A directory held open is flushed through a second handle opened from the one held, not
    /// through its name: after a rename its old name reaches nothing and the flush still goes
    /// through. A handle that shares no writing stops that second open with a sharing violation,
    /// where a flush that did nothing would succeed and one made through the held handle itself
    /// would be refused for want of the right.
    #[cfg(windows)]
    #[test]
    fn a_held_directory_is_flushed_through_a_second_handle_opened_from_it() {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };

        let root = Scratch::new("held");
        let named = root.0.join("held");
        std::fs::create_dir(&named).expect("a directory to hold");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&named)
            .expect("the directory is held open");
        flush_held_directory(&held, NameKind::File)
            .expect("a directory this account adds files to is flushed");
        flush_held_directory(&held, NameKind::Directory).expect("and one it adds directories to");

        let moved = root.0.join("moved");
        std::fs::rename(&named, &moved).expect("the held directory is renamed");
        assert_eq!(
            flush_directory(&named, NameKind::File)
                .expect_err("its old name reaches nothing")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        flush_held_directory(&held, NameKind::File)
            .expect("the directory the handle holds is flushed wherever its name went");

        let unshared = std::fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&moved)
            .expect("a handle that shares no writing");
        for kind in [NameKind::File, NameKind::Directory] {
            let refused = flush_held_directory(&held, kind)
                .expect_err("the second handle may add to the directory, which that one forbids");
            assert_eq!(
                refused.raw_os_error(),
                Some(ERROR_SHARING_VIOLATION.cast_signed()),
                "{kind:?}: {refused}"
            );
        }
        drop(unshared);
        flush_held_directory(&held, NameKind::File).expect("and with it gone, the flush is made");
        drop(held);
    }

    /// A first publication gives the file its name, and one to a name that is taken answers that
    /// it exists and leaves both files as they were.
    #[test]
    fn a_publication_never_replaces_a_name_that_is_taken() {
        let root = Scratch::new("publication");
        let (first, second, name) = (
            root.0.join("first"),
            root.0.join("second"),
            root.0.join("name"),
        );
        std::fs::write(&first, b"first").expect("the first file");
        std::fs::write(&second, b"second").expect("the second file");
        publish_without_replacing(&first, &name).expect("the name is free");
        assert_eq!(std::fs::read(&name).expect("readable"), b"first");
        // On Windows and Android the name moved, since no link was made; elsewhere the file keeps
        // both names until the caller removes one.
        assert_eq!(
            first.exists(),
            !cfg!(any(windows, target_os = "android")),
            "{}",
            first.display()
        );
        let taken = publish_without_replacing(&second, &name).expect_err("the name is taken");
        assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists, "{taken}");
        assert_eq!(std::fs::read(&name).expect("readable"), b"first");
        assert_eq!(std::fs::read(&second).expect("readable"), b"second");
    }

    /// A name that holds a NUL is refused before anything is given a name, on every platform: a
    /// native call reads a name only as far as its first NUL, which can name another file.
    #[test]
    fn a_name_holding_a_nul_is_refused_and_nothing_moves() {
        let root = Scratch::new("nul");
        let (first, name) = (root.0.join("first"), root.0.join("name"));
        std::fs::write(&first, b"first").expect("the file");
        let with_nul = |path: &Path| {
            let mut held = path.as_os_str().to_owned();
            held.push("\0suffix");
            PathBuf::from(held)
        };
        #[cfg_attr(not(windows), expect(unused_mut, reason = "only Windows adds cases"))]
        let mut cases = vec![
            (with_nul(&first), name.clone()),
            (first.clone(), with_nul(&name)),
        ];
        // A verbatim name goes to the native call as it is, without the standard library's
        // conversion, which refuses a NUL on its own.
        #[cfg(windows)]
        {
            let verbatim = |path: &Path| PathBuf::from(format!(r"\\?\{}", path.display()));
            cases.push((with_nul(&verbatim(&first)), verbatim(&name)));
            cases.push((verbatim(&first), with_nul(&verbatim(&name))));
        }
        for (from, to) in cases {
            let refused = publish_without_replacing(&from, &to).expect_err("a NUL in a name");
            assert_eq!(
                refused.kind(),
                std::io::ErrorKind::InvalidInput,
                "{refused}"
            );
            assert_eq!(std::fs::read(&first).expect("readable"), b"first");
            assert!(!name.exists(), "nothing was given the name");
        }
    }

    /// On Windows a name reaches the native call the way the standard library gives names to its
    /// own: a verbatim name as it is, any other made absolute, and from 248 characters with its
    /// NUL given the verbatim prefix that lifts the old limit, for a drive, a share and a device.
    #[cfg(windows)]
    #[test]
    fn a_name_is_given_to_windows_as_the_standard_library_gives_it() {
        let native = |name: &str| {
            let wide = native_name(Path::new(name)).expect("a name");
            assert_eq!(wide.last(), Some(&0), "{name}");
            String::from_utf16(&wide[..wide.len() - 1]).expect("the name")
        };
        let long = "a".repeat(300);
        assert_eq!(native(r"C:\short\name"), r"C:\short\name");
        assert_eq!(native(&format!(r"C:\{long}")), format!(r"\\?\C:\{long}"));
        assert_eq!(
            native(&format!(r"\\server\share\{long}")),
            format!(r"\\?\UNC\server\share\{long}")
        );
        assert_eq!(
            native(&format!(r"\\.\C:\{long}")),
            format!(r"\\?\C:\{long}")
        );
        for verbatim in [r"\\?\C:\x", r"\??\C:\x"] {
            assert_eq!(native(verbatim), verbatim);
        }
        let refused = native_name(Path::new("C:\\a\0b\\c")).expect_err("a NUL in a name");
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::InvalidInput,
            "{refused}"
        );
        // The prefix begins where the name and its NUL reach 248 characters.
        let under = format!(r"C:\{}", "a".repeat(243));
        assert_eq!(under.len(), 246);
        assert_eq!(native(&under), under);
        let at = format!(r"C:\{}", "a".repeat(244));
        assert_eq!(native(&at), format!(r"\\?\{at}"));
    }

    /// On Windows a file is given its name where the names run past the old limit of 260
    /// characters, as the standard library's own file calls manage, and where they are verbatim.
    #[cfg(windows)]
    #[test]
    fn a_name_past_the_old_path_limit_is_given() {
        let root = Scratch::new("long");
        let mut directory = root.0.clone();
        while directory.as_os_str().len() < 300 {
            directory.push("a-directory-of-a-long-name");
        }
        std::fs::create_dir_all(&directory).expect("a deep directory");
        let (first, name) = (directory.join("first"), directory.join("name"));
        std::fs::write(&first, b"first").expect("the file");
        publish_without_replacing(&first, &name).expect("given past the old limit");
        assert_eq!(std::fs::read(&name).expect("readable"), b"first");
        assert!(!first.exists(), "moved");

        let verbatim = |path: &Path| PathBuf::from(format!(r"\\?\{}", path.display()));
        let (second, other) = (root.0.join("second"), root.0.join("other"));
        std::fs::write(&second, b"second").expect("the file");
        publish_without_replacing(&verbatim(&second), &verbatim(&other))
            .expect("given by verbatim names");
        assert_eq!(std::fs::read(&other).expect("readable"), b"second");
    }

    /// [`retry_while_held_until`] with a deadline one `bound` from now, as [`retry_while_held`]
    /// takes one [`HELD_RENAME_BOUND`] from now. These tests shorten it.
    fn retry_within(
        bound: std::time::Duration,
        rename: impl FnMut() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        retry_while_held_until(std::time::Instant::now() + bound, rename)
    }

    /// A deadline that has already passed still has the rename made once, which succeeds where
    /// nothing holds what it needs, and is not made again after a refusal.
    #[test]
    fn a_rename_is_made_once_after_its_deadline() {
        let passed = std::time::Instant::now();
        let mut attempts = 0;
        retry_while_held_until(passed, || {
            attempts += 1;
            Ok(())
        })
        .expect("made at once");
        assert_eq!(attempts, 1);

        let mut attempts = 0;
        let refused = retry_while_held_until(passed, || {
            attempts += 1;
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        assert_eq!(
            refused.expect_err("refused").kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(attempts, 1);
    }

    /// On Windows a hold met after the deadline is answered with its refusal at once: nothing is
    /// tried again.
    #[cfg(windows)]
    #[test]
    fn a_hold_met_after_the_deadline_is_not_tried_again() {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

        let passed = std::time::Instant::now();
        let mut attempts = 0;
        let refused = retry_while_held_until(passed, || {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(
                ERROR_SHARING_VIOLATION.cast_signed(),
            ))
        });
        assert_eq!(
            refused.expect_err("refused").raw_os_error(),
            Some(ERROR_SHARING_VIOLATION.cast_signed())
        );
        assert_eq!(attempts, 1);
    }

    /// A rename that fails any other way than a hold is answered at once, after one attempt, on
    /// every platform.
    #[test]
    fn a_rename_that_fails_another_way_is_tried_once() {
        let mut attempts = 0;
        let answer = retry_within(std::time::Duration::from_secs(5), || {
            attempts += 1;
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        });
        assert_eq!(
            answer.expect_err("refused").kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(attempts, 1);
    }

    /// Elsewhere than Windows a rename is tried once, whatever it answers.
    #[cfg(not(windows))]
    #[test]
    fn elsewhere_a_refused_rename_is_tried_once() {
        /// Permission denied, as macOS and Linux number it.
        const EACCES: i32 = 13;

        let mut attempts = 0;
        let answer = retry_within(std::time::Duration::from_secs(5), || {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(EACCES))
        });
        assert_eq!(answer.expect_err("refused").raw_os_error(), Some(EACCES));
        assert_eq!(attempts, 1);
    }

    /// A hold that gives way to another error answers with that error at once.
    #[cfg(windows)]
    #[test]
    fn a_hold_followed_by_another_error_answers_with_the_other_error() {
        use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

        let mut attempts = 0;
        let answer = retry_within(std::time::Duration::from_secs(5), || {
            attempts += 1;
            if attempts == 1 {
                Err(std::io::Error::from_raw_os_error(
                    ERROR_ACCESS_DENIED.cast_signed(),
                ))
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        });
        assert_eq!(
            answer.expect_err("refused").kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(attempts, 2);
    }

    /// A hold that outlasts the bound is answered with the last refusal, unchanged, once the bound
    /// has passed and not long after.
    #[cfg(windows)]
    #[test]
    fn a_hold_that_outlasts_the_bound_answers_with_its_refusal_unchanged() {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

        let bound = std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        let mut attempts = 0;
        let answer = retry_within(bound, || {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(
                ERROR_SHARING_VIOLATION.cast_signed(),
            ))
        });
        let took = started.elapsed();
        assert_eq!(
            answer.expect_err("refused").raw_os_error(),
            Some(ERROR_SHARING_VIOLATION.cast_signed())
        );
        assert!(attempts > 1, "tried again: {attempts}");
        assert!(took >= bound, "{took:?}");
        assert!(took < bound + std::time::Duration::from_secs(2), "{took:?}");
    }

    /// No attempt starts once the bound has passed, although the pause cut short at the bound has
    /// ended past it and an attempt then would succeed: the refusal made within the bound is the
    /// answer, and nothing is renamed after the deadline.
    #[cfg(windows)]
    #[test]
    fn no_attempt_starts_once_the_bound_has_passed() {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

        let bound = std::time::Duration::from_millis(50);
        let mut attempts = 0;
        let answer = retry_within(bound, || {
            attempts += 1;
            if attempts > 1 {
                return Ok(());
            }
            // The first attempt ends 1.5 ms before the bound, so the pause after it, 2 ms at first,
            // is cut short at the bound.
            let first = std::time::Instant::now();
            while first.elapsed() < bound - std::time::Duration::from_micros(1500) {
                std::hint::spin_loop();
            }
            Err(std::io::Error::from_raw_os_error(
                ERROR_SHARING_VIOLATION.cast_signed(),
            ))
        });
        assert_eq!(attempts, 1, "an attempt started after the bound");
        assert_eq!(
            answer.expect_err("refused within the bound").raw_os_error(),
            Some(ERROR_SHARING_VIOLATION.cast_signed())
        );
    }

    /// Holds `file` with a handle that shares reading and writing but not its deletion, as a
    /// program that reads each file as it is written does for a moment.
    #[cfg(windows)]
    fn hold_without_shared_deletion(file: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(file)
            .expect("the file is held")
    }

    /// A file named `from` and one named `to`, each holding its own name, in a directory of this
    /// test's own.
    #[cfg(windows)]
    fn two_files(name: &str) -> (Scratch, PathBuf, PathBuf) {
        let root = Scratch::new(name);
        let (from, to) = (root.0.join("from"), root.0.join("to"));
        std::fs::write(&from, b"from").expect("the new file");
        std::fs::write(&to, b"to").expect("the file it replaces");
        (root, from, to)
    }

    /// A rename over a file another program holds without sharing its deletion is refused as
    /// access denied, and is made once that program lets go, within the bound. So is a rename of a
    /// file held that way, which is refused as a sharing violation.
    #[cfg(windows)]
    #[test]
    fn a_rename_is_made_once_the_file_it_needs_is_let_go() {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};

        for (held, refused) in [
            ("to", ERROR_ACCESS_DENIED),
            ("from", ERROR_SHARING_VIOLATION),
        ] {
            let (_root, from, to) = two_files(&format!("held-{held}"));
            let holding = hold_without_shared_deletion(if held == "to" { &to } else { &from });
            assert_eq!(
                std::fs::rename(&from, &to)
                    .expect_err("refused while held")
                    .raw_os_error(),
                Some(refused.cast_signed()),
                "{held}"
            );
            let started = std::time::Instant::now();
            let letting_go = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                drop(holding);
            });
            retry_within(std::time::Duration::from_secs(5), || {
                std::fs::rename(&from, &to)
            })
            .unwrap_or_else(|error| panic!("{held}: renamed once let go: {error}"));
            letting_go.join().expect("let go");
            assert!(
                started.elapsed() >= std::time::Duration::from_millis(250),
                "{held}: not renamed before it was let go"
            );
            assert_eq!(std::fs::read(&to).expect("readable"), b"from", "{held}");
        }
    }

    /// A file held past the bound is not replaced: the rename is refused with the refusal Windows
    /// gave, the new file is where it was and the old one holds what it held.
    #[cfg(windows)]
    #[test]
    fn a_file_held_past_the_bound_is_not_replaced() {
        use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

        let (_root, from, to) = two_files("held-past");
        let holding = hold_without_shared_deletion(&to);
        let bound = std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        let refused = retry_within(bound, || std::fs::rename(&from, &to))
            .expect_err("refused for as long as it is held");
        let took = started.elapsed();
        drop(holding);
        assert_eq!(
            refused.raw_os_error(),
            Some(ERROR_ACCESS_DENIED.cast_signed())
        );
        assert!(took >= bound, "{took:?}");
        assert_eq!(std::fs::read(&from).expect("still there"), b"from");
        assert_eq!(std::fs::read(&to).expect("readable"), b"to");
    }

    /// The flush of a held directory is asked of the operating system through the second handle,
    /// which refuses a handle that may not write and flushes through one that may add a file.
    #[cfg(windows)]
    #[test]
    fn the_held_flush_is_asked_of_the_operating_system() {
        use std::os::windows::fs::OpenOptionsExt as _;
        use std::os::windows::io::AsHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
        };

        // The directory opens again with nothing more than the right to read its attributes, as
        // the first call shows, so what refuses in the second is the flush: a flush that opened
        // the second handle and never asked for the flush would return success instead.
        let root = Scratch::new("held-asked");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&root.0)
            .expect("the directory is held open");
        super::windows::reopen_directory(held.as_handle(), FILE_READ_ATTRIBUTES)
            .expect("the directory opens again with the right to read its attributes");
        assert_eq!(
            flush_held_through(held.as_handle(), FILE_READ_ATTRIBUTES)
                .expect_err("a flush through a handle that may not write")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        flush_held_through(held.as_handle(), FILE_ADD_FILE)
            .expect("and through one that may add a file, the flush is made");
        drop(held);
    }
}
