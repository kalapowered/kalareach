//! The identity an operating system records a permission against.
//!
//! On macOS a privacy grant belongs to a signed application, not to a path and not to a person.
//! Two consequences run through the whole of setup. A grant given to one identity does nothing for
//! another, so an application whose identity moves between launches asks for the same permissions
//! again every time. And a grant reaches a process when it starts, so an application that was
//! running when the grant was given is still running without it.
//!
//! That is why setup checks this first. Guiding somebody through four settings panes and then
//! discovering the grants were recorded against a build directory is a waste of their afternoon.
//!
//! # What this reads
//!
//! The bundle identity this build declares, the executable this process is running from, where
//! that executable sits, and the signature on it, read through the platform's own signing tool
//! against that exact path. A signature that names no authority is one the operating system will
//! not recognise again after a rebuild, which is the whole of why setup asks: an ad-hoc signature
//! changes with every build and every grant given to it goes with the old one.
//!
//! What it does not establish is that a permission has been granted. Nothing can, short of
//! performing the operation the permission guards, and the report says so wherever it is shown.
//!
//! # The host's worker
//!
//! Sessions run in a worker the host on this machine starts, and a permission a tool needs is the
//! worker's to hold. The host names the program it starts, and this module reads the signature on
//! that file the way it reads its own: the host names a file and supplies no verdict, and the
//! verdict is that the file is signed, verifies, is not ad hoc and is signed by the same team as
//! this application. That is an advice and not an access decision: the operating system matches a
//! grant to the code that asks for it when it asks, whatever this module concluded. The reading is
//! a signature observation with change detection. The file is looked at before and after the
//! signing tool runs, and a file that moved in between is not read. What is compared is the file
//! the path leads to at each look, so a link, or a directory on the path, that is pointed at
//! another file and back again between the looks is not seen: the file at the path has the same
//! device, inode and times at both, and the two runs of the tool may have read different files. It
//! proves neither that a worker already running is that file nor that the next start launches it,
//! and the report says so.
//!
//! A host that is paired and not on this machine names a path of somebody else's machine. It is
//! never read.

use serde::Serialize;

/// The operating system this application is running on, as setup tells its page.
///
/// The page shows a macOS permission card only on macOS, and picks the list of what each check does
/// from this, so it is a closed set and not the operating system's own name for itself. It is
/// internal to the companion: it travels from this command to the page and goes nowhere else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    /// macOS, where a privacy grant belongs to a signed application.
    Macos,
    /// Linux.
    Linux,
    /// Windows.
    Windows,
    /// Any other operating system this application is built for.
    Other,
}

impl Platform {
    /// The platform a build runs on, from the name the standard library gives its target.
    #[must_use]
    pub fn of(operating_system: &str) -> Self {
        match operating_system {
            "macos" => Self::Macos,
            "linux" => Self::Linux,
            "windows" => Self::Windows,
            _ => Self::Other,
        }
    }

    /// The platform this process is running on.
    #[must_use]
    pub fn current() -> Self {
        Self::of(std::env::consts::OS)
    }
}

/// What the operating system would record a permission against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Identity {
    /// The operating system this application runs on.
    pub platform: Platform,
    /// The bundle identifier this build declares. This is the name a grant is filed under.
    pub application_id: String,
    /// The version this build declares.
    pub application_version: String,
    /// The executable this process is running from.
    pub executable: Option<String>,
    /// Whether that executable sits inside an application bundle.
    pub bundled: bool,
    /// The signing identity on that executable, as the platform's own tool names it.
    pub signature: Signature,
    /// Whether the identity is the same on the next launch.
    pub stable: bool,
    /// Why it is not, when it is not.
    pub instability: Option<String>,
    /// What this check did not establish, always stated.
    pub unverified: String,
    /// The host build this application is in contact with, where it is in contact with one.
    pub host_build: Option<String>,
    /// The environment that host owns.
    pub host_environment: Option<String>,
    /// What this application read of the program that host starts as a worker.
    pub helper: Helper,
}

/// Which host this application is in contact with, and whether its files are on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Contact {
    /// The host on this machine, as its owner reads it.
    Here {
        /// The host's build.
        build: String,
        /// The environment the host owns.
        environment: String,
        /// The program the host says it starts as a worker. Absent from a host built before this
        /// member, and when the path of its worker is not valid Unicode text.
        worker_program: Option<String>,
    },
    /// A host this device is paired with. It is somewhere else, and what it says of its files is
    /// not about files here.
    Elsewhere {
        /// The host's build.
        build: String,
        /// The environment the host owns.
        environment: String,
    },
}

/// Chooses what the host said of itself to read, by whose host it is.
///
/// Only the owner at this machine is told the path of a file that is on it. A host reached by
/// pairing is told nothing here whatever it sends: its path names a file of another machine.
#[must_use]
pub fn contact(
    owner: bool,
    build: String,
    environment: String,
    worker_program: Option<String>,
) -> Contact {
    if owner {
        Contact::Here {
            build,
            environment,
            worker_program,
        }
    } else {
        Contact::Elsewhere { build, environment }
    }
}

/// Where the reading of the host's worker stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperStatus {
    /// This application is in contact with no host.
    NoHost,
    /// The host is a paired one, somewhere else.
    Elsewhere,
    /// The host on this machine did not name a worker: it is of an earlier release, or the path of
    /// its worker is not valid Unicode text.
    NotReported,
    /// The host named something that is not a file this application can read.
    Refused,
    /// The host named a file, and what was read of it is in the rest of the report.
    Named,
}

/// What this application read of the program the host on this machine starts as a worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Helper {
    /// Where the reading stands.
    pub status: HelperStatus,
    /// The file the host named, as it said it.
    pub program: Option<String>,
    /// The signature read on that file, where one was asked of the platform.
    pub signature: Option<Signature>,
    /// Whether the file's identity is one a grant survives a rebuild under: signed, verified, not
    /// ad hoc, and by the team this application is signed by.
    pub stable: bool,
    /// Why not, or what was not read, in words.
    pub note: Option<String>,
    /// What this reading never establishes, always stated.
    pub unverified: String,
}

/// What reading the worker's file never establishes, in the words the assistant shows.
const HELPER_UNVERIFIED: &str = "This reads the signature on the file the host names, once, now. \
                                 It does not show that a worker that is already running is that \
                                 file, or that the host starts the same file next time. The file \
                                 is checked before and after the reading, and a link or a \
                                 directory on its path that was pointed at another file and back \
                                 between the two checks would not be seen.";

/// The signature on an executable, as the platform reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Signature {
    /// Whether the platform read a signature at all.
    pub read: bool,
    /// The authority that signed it, where there is one. Absent for an ad-hoc signature.
    pub authority: Option<String>,
    /// The team the signature belongs to, where the signature carries one.
    pub team: Option<String>,
    /// The identifier the signature seals, which is what a grant is filed under.
    pub identifier: Option<String>,
    /// Whether the signature is ad-hoc, which is one this machine made and nobody else can check.
    pub ad_hoc: bool,
    /// Whether the platform verified the signature against what it seals, rather than only reading
    /// it. A bundle whose contents were changed after it was signed fails this.
    pub valid: bool,
    /// What the platform said, where it would not answer.
    pub refusal: Option<String>,
}

impl Signature {
    /// A signature nobody read.
    #[must_use]
    pub fn unread(refusal: impl Into<String>) -> Self {
        Self {
            read: false,
            authority: None,
            team: None,
            identifier: None,
            ad_hoc: false,
            valid: false,
            refusal: Some(refusal.into()),
        }
    }

    /// Whether this signature is one the operating system recognises again after a rebuild.
    #[must_use]
    pub fn is_durable(&self) -> bool {
        self.read && self.valid && !self.ad_hoc && self.authority.is_some()
    }
}

/// What this check never establishes, in the words the assistant shows.
const UNVERIFIED: &str = "This reads the identity a grant is filed under, and the signature on it. \
                          It cannot tell you a permission has been granted: on this platform the \
                          only way to establish that is to perform the operation the permission \
                          guards.";

/// Reads the identity of this application, and of the worker the host on this machine starts.
///
/// `contact` is the host this application is in contact with, where it is in contact with one. It
/// is absent when there is no host, which is an ordinary state at first start rather than a
/// failure.
#[must_use]
pub fn read(application_id: &str, application_version: &str, contact: Option<Contact>) -> Identity {
    let executable = std::env::current_exe()
        .ok()
        .map(|path| path.display().to_string());
    let bundled = executable.as_deref().is_some_and(inside_bundle);
    let signature = executable.as_deref().map_or_else(
        || Signature::unread("this application could not read its own path"),
        read_signature,
    );
    let instability = match executable.as_deref() {
        Some(path) => unstable(path, bundled, &signature),
        // An application that cannot say which file it is cannot say what a grant would be filed
        // under either, and that is the least stable answer there is.
        None => Some(
            "This application could not read its own path, so what the operating system would \
             file a grant under is not established here."
                .to_owned(),
        ),
    };
    let helper = helper_of(contact.as_ref(), &signature, &read_signature);
    let (host_build, host_environment) = match contact {
        Some(
            Contact::Here {
                build, environment, ..
            }
            | Contact::Elsewhere { build, environment },
        ) => (Some(build), Some(environment)),
        None => (None, None),
    };
    Identity {
        platform: Platform::current(),
        application_id: application_id.to_owned(),
        application_version: application_version.to_owned(),
        executable,
        bundled,
        signature,
        stable: instability.is_none(),
        instability,
        unverified: UNVERIFIED.to_owned(),
        host_build,
        host_environment,
        helper,
    }
}

/// Reads the worker the host names, through `signature_of` for the one file the host names, and
/// reads nothing for a host that names no file here.
///
/// `own` is the signature on this application. `signature_of` is the reader of a signature on a
/// path, which is [`read_signature`] outside a test.
#[must_use]
pub fn helper_of(
    contact: Option<&Contact>,
    own: &Signature,
    signature_of: &dyn Fn(&str) -> Signature,
) -> Helper {
    let said = |status, program: Option<String>, note: Option<&str>| Helper {
        status,
        program,
        signature: None,
        stable: false,
        note: note.map(str::to_owned),
        unverified: HELPER_UNVERIFIED.to_owned(),
    };
    match contact {
        None => said(HelperStatus::NoHost, None, None),
        Some(Contact::Elsewhere { .. }) => said(
            HelperStatus::Elsewhere,
            None,
            Some(
                "This host is paired from somewhere else, so the program it starts is a file of \
                 another machine and is not read here.",
            ),
        ),
        Some(Contact::Here {
            worker_program: None,
            ..
        }) => said(
            HelperStatus::NotReported,
            None,
            Some(
                "This host did not report its worker, so the file it starts is not named and \
                 its signature was not read.",
            ),
        ),
        Some(Contact::Here {
            worker_program: Some(program),
            ..
        }) => {
            if let Some(refusal) = helper_refusal(program) {
                return said(
                    HelperStatus::Refused,
                    Some(program.clone()),
                    Some(refusal.as_str()),
                );
            }
            let signature = signature_of(program);
            let verdict = helper_verdict(program, own, &signature);
            Helper {
                status: HelperStatus::Named,
                program: Some(program.clone()),
                signature: Some(signature),
                stable: verdict.is_none(),
                note: verdict,
                unverified: HELPER_UNVERIFIED.to_owned(),
            }
        }
    }
}

/// Why a path the host named is not a file this application will read, when it is not.
///
/// The host's words are a claim. What is read is a regular file at an absolute path, followed
/// through any link, because a directory or a pipe is not a program and the signing tool would
/// wait on a pipe.
#[must_use]
pub fn helper_refusal(program: &str) -> Option<String> {
    if program.is_empty() {
        return Some("The host named no program.".to_owned());
    }
    let path = std::path::Path::new(program);
    if !path.is_absolute() {
        return Some(format!(
            "The host named {program}, which is not an absolute path, so it is not a file this \
             application can find."
        ));
    }
    match std::fs::metadata(path) {
        Ok(found) if found.is_file() => None,
        Ok(_) => Some(format!(
            "The host named {program}, which is not a regular file."
        )),
        Err(error) => Some(format!(
            "The host named {program}, which this application cannot examine: {}.",
            error.kind()
        )),
    }
}

/// Whether a worker's signature is one a grant filed against it survives a rebuild under, and why
/// not when it is not.
///
/// The worker passes when its signature was read, the platform verified it, no machine made it for
/// this file alone, an authority stands behind it, and the team that signed it is the team that
/// signed this application. Both teams have to be named: two signatures that name none are not the
/// same team. This application's own signature has to be one a grant is filed under for the
/// comparison to mean anything.
#[must_use]
pub fn helper_verdict(program: &str, own: &Signature, helper: &Signature) -> Option<String> {
    // The worker's own reading comes first: where nothing could be read, as on a platform with no
    // signing tool, the reason is the platform's, and a remark about this application's signature
    // would be a different matter that the page does not show there.
    if !helper.read {
        return Some(format!(
            "The signature on {program} could not be read{}.",
            helper
                .refusal
                .as_deref()
                .map_or_else(String::new, |said| format!(": {said}"))
        ));
    }
    if !own.is_durable() {
        return Some(
            "This application's own signature is not one the operating system recognises again \
             after a rebuild, so the worker's cannot be compared with it."
                .to_owned(),
        );
    }
    if !helper.valid {
        return Some(format!(
            "The operating system did not verify {program} against the signature it carries, so \
             a grant given to it may not be there next time."
        ));
    }
    if helper.ad_hoc || helper.authority.is_none() {
        return Some(format!(
            "{program} carries an ad-hoc signature, which is one this machine made for this file \
             and nothing else can vouch for. A grant given to it is lost with the next build of \
             the worker."
        ));
    }
    match (own.team.as_deref(), helper.team.as_deref()) {
        (Some(ours), Some(theirs)) if ours == theirs => None,
        (Some(ours), Some(theirs)) => Some(format!(
            "{program} is signed by the team {theirs}, and this application by the team {ours}."
        )),
        _ => Some(format!(
            "A team is named on only one of the signatures, or on neither, so {program} cannot \
             be shown to be signed by the team that signed this application."
        )),
    }
}

/// Whether an executable sits inside an application bundle.
#[must_use]
pub fn inside_bundle(executable: &str) -> bool {
    executable.contains(".app/Contents/MacOS/")
}

/// Why this executable's identity would not be the same on the next launch.
///
/// Three answers, and each says what the person can do about it.
///
/// A signature no authority stands behind is the one that matters most, and it is the one a path
/// cannot show. An ad-hoc signature is one this machine made for this file; the operating system
/// files a grant against it, and the next build gets a different one. A signature from a
/// development or distribution authority stays the same across builds, which is what makes a grant
/// given today still a grant tomorrow.
///
/// A bundle is the second. An executable that is not in one has no bundle identity for the
/// platform to file anything under, and one inside a build directory is a bundle the next build
/// overwrites.
#[must_use]
pub fn unstable(executable: &str, bundled: bool, signature: &Signature) -> Option<String> {
    if !signature.read {
        return Some(format!(
            "The signature on {executable} could not be read{}. A permission the operating system \
             grants is filed against a signed application, so what a grant given now would be \
             filed under is not established.",
            signature
                .refusal
                .as_deref()
                .map_or_else(String::new, |said| format!(": {said}"))
        ));
    }
    if !signature.valid {
        return Some(format!(
            "The operating system did not verify {executable} against the signature it carries. A \
             bundle whose contents changed after it was signed is one the platform treats as a \
             different application, so a grant given now may not be there next time. Install a \
             signed build before granting anything."
        ));
    }
    if signature.ad_hoc || signature.authority.is_none() {
        return Some(format!(
            "{executable} carries an ad-hoc signature, which is one this machine made for this \
             file and nothing else can vouch for. The operating system files a grant against it, \
             and the next build of this application carries a different one, so every grant given \
             now has to be given again. Install a signed build before granting anything."
        ));
    }
    if !bundled {
        return Some(format!(
            "This build is running from {executable}, which is not an application bundle, so \
             there is no bundle identity for a grant to be filed under. Install the application \
             before granting anything."
        ));
    }
    for directory in BUILD_DIRECTORIES {
        if executable.contains(directory) {
            return Some(format!(
                "This build is running from {executable}, which is inside a build directory. The \
                 next build writes a new bundle there, so a grant given now belongs to a bundle \
                 that will have been replaced. Install the application before granting anything."
            ));
        }
    }
    None
}

/// Reads the signature on one executable, through the platform's own signing tool.
///
/// The tool is run with an argument vector against one path, its output is read, and nothing else
/// happens. On a platform with no such tool the answer says the signature was not read, which is
/// what it is. The file is looked at before the tool runs and after, and a file that moved or that
/// could not be looked at is not read: the tool is run twice, and each run is of the path as it is
/// when it runs.
#[must_use]
pub fn read_signature(executable: &str) -> Signature {
    if !cfg!(target_os = "macos") {
        return Signature::unread("this platform has no signing tool this application reads");
    }
    observed(executable, &stamp_of, &describe_and_verify)
}

/// Runs `tool` on a path between two looks at the file, and reads nothing when the file is not
/// the same at both.
///
/// A file that is replaced, or rewritten and put back, between the tool's two runs would give a
/// team from one file and a verdict from another. What is compared is what a person could not set
/// back: the device, the inode, the length and the times of modification and of change, in the
/// finest steps the platform keeps. A path that is a link is followed, so a link pointed at another
/// file and left there between the looks is a moved file. A link, or a directory on the path, that
/// is pointed at another file and back again between the looks is not seen: the file the path leads
/// to has the same stamp at both, and the two runs of the tool may have read different files. What
/// this gives is an observation of one file, not a guarantee that both runs read it.
#[must_use]
pub fn observed<S: PartialEq>(
    path: &str,
    stamp: &dyn Fn(&str) -> Option<S>,
    tool: &dyn Fn(&str) -> Signature,
) -> Signature {
    let Some(before) = stamp(path) else {
        return Signature::unread("the file could not be examined before its signature was read");
    };
    let signature = tool(path);
    match stamp(path) {
        Some(after) if after == before => signature,
        Some(_) => Signature::unread("the file changed while its signature was read"),
        None => Signature::unread("the file could not be examined after its signature was read"),
    }
}

/// What identifies one regular file at one moment.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    /// The device and the inode.
    object: (u64, u64),
    /// The length in bytes.
    length: u64,
    /// The last modification: seconds and nanoseconds.
    modified: (i64, i64),
    /// The last change of the file or its record, which a rewrite cannot set back.
    changed: (i64, i64),
}

/// Looks at the regular file a path leads to, through any link, or at nothing.
#[cfg(unix)]
#[must_use]
pub fn stamp_of(path: &str) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let found = std::fs::metadata(path).ok()?;
    found.is_file().then(|| FileStamp {
        object: (found.dev(), found.ino()),
        length: found.len(),
        modified: (found.mtime(), found.mtime_nsec()),
        changed: (found.ctime(), found.ctime_nsec()),
    })
}

/// A platform that has no signing tool reads no signature, so it looks at nothing.
#[cfg(not(unix))]
#[must_use]
pub fn stamp_of(_path: &str) -> Option<FileStamp> {
    None
}

/// Describes the signature on one executable with the platform's tool, and has the platform verify
/// it.
fn describe_and_verify(executable: &str) -> Signature {
    if !std::path::Path::new(SIGNING_TOOL).is_file() {
        return Signature::unread("the platform's signing tool is not installed");
    }
    // On a thread, with a deadline. The signing tool talks to the platform's own services, and a
    // setup screen that could not answer because one of those was busy would be a worse answer
    // than one that says the signature was not read.
    let (sender, receiver) = std::sync::mpsc::channel();
    let owned = executable.to_owned();
    std::thread::spawn(move || {
        let _ = sender.send(
            std::process::Command::new(SIGNING_TOOL)
                .args(["-d", "--verbose=2", &owned])
                .stdin(std::process::Stdio::null())
                .output(),
        );
    });
    let Ok(answered) = receiver.recv_timeout(SIGNING_BOUND) else {
        return Signature::unread("the platform's signing tool did not answer");
    };
    let Ok(output) = answered else {
        return Signature::unread("the platform's signing tool could not be run");
    };
    // The tool prints its description on the error stream, which is where these fields are.
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    if !output.status.success() {
        return Signature::unread(first_line(&said));
    }
    Signature {
        read: true,
        authority: field(&said, "Authority="),
        team: field(&said, "TeamIdentifier=").filter(|team| team != "not set"),
        identifier: field(&said, "Identifier="),
        ad_hoc: is_ad_hoc(&said),
        // Reading a signature is not checking it. This is the second question, and the one that
        // catches a bundle whose contents changed after it was signed.
        valid: verifies(executable),
        refusal: None,
    }
}

/// Whether the platform verifies this executable against the signature it carries.
///
/// `--strict` refuses the leniencies the tool would otherwise allow, and `--deep` reaches the
/// bundle's own contents rather than stopping at its outermost seal. A tool that does not answer
/// inside its allowance is a signature this host has not verified.
fn verifies(executable: &str) -> bool {
    let (sender, receiver) = std::sync::mpsc::channel();
    let owned = executable.to_owned();
    std::thread::spawn(move || {
        let _ = sender.send(
            std::process::Command::new(SIGNING_TOOL)
                .args(["--verify", "--deep", "--strict", &owned])
                .stdin(std::process::Stdio::null())
                .output(),
        );
    });
    receiver
        .recv_timeout(SIGNING_BOUND)
        .ok()
        .and_then(Result::ok)
        .is_some_and(|output| output.status.success())
}

/// How long the signing tool is given before the report says the signature was not read.
const SIGNING_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether the tool's description says this signature is ad-hoc.
///
/// The two fields that say so, and nothing else. Looking for the word anywhere in the description
/// would find it in the path of an application that happens to live in a directory called `adhoc`,
/// and telling somebody to install a signed build of the signed build they have is not a message
/// worth shipping.
fn is_ad_hoc(said: &str) -> bool {
    if field(said, "Signature=").is_some_and(|value| value.contains("adhoc")) {
        return true;
    }
    said.lines()
        .filter(|line| line.trim_start().starts_with("CodeDirectory "))
        .any(|line| {
            line.split_whitespace()
                .find_map(|word| word.strip_prefix("flags="))
                .is_some_and(|flags| flags.contains("adhoc"))
        })
}

/// The platform's own signing tool.
const SIGNING_TOOL: &str = "/usr/bin/codesign";

/// The first value of one field of the tool's description.
fn field(said: &str, name: &str) -> Option<String> {
    said.lines()
        .find_map(|line| line.strip_prefix(name))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The first line of what a tool said, for a message a person reads.
fn first_line(said: &str) -> String {
    said.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("it said nothing")
        .to_owned()
}

/// Path fragments that say a bundle is a build product rather than an installation.
const BUILD_DIRECTORIES: &[&str] = &["/target/", "/build/", "/DerivedData/", "/dist/"];

#[cfg(test)]
mod tests {
    use super::*;

    /// A signature an authority stands behind.
    fn signed() -> Signature {
        Signature {
            read: true,
            authority: Some("Developer ID Application: Kala".to_owned()),
            team: Some("ABCDE12345".to_owned()),
            identifier: Some("to.kala.reach".to_owned()),
            ad_hoc: false,
            valid: true,
            refusal: None,
        }
    }

    #[test]
    fn a_signature_the_platform_would_not_verify_is_not_stable() {
        let unverified = Signature {
            valid: false,
            ..signed()
        };
        assert!(!unverified.is_durable());
        let said = unstable(
            "/Applications/KalaReach.app/Contents/MacOS/kalareach-companion",
            true,
            &unverified,
        )
        .expect("a signature the platform did not verify is not stable");
        assert!(said.contains("did not verify"));
        assert!(said.contains("changed after it was signed"));
    }

    #[test]
    fn an_installed_signed_bundle_keeps_its_identity() {
        let path = "/Applications/KalaReach.app/Contents/MacOS/kalareach-companion";
        assert!(inside_bundle(path));
        assert!(signed().is_durable());
        assert_eq!(unstable(path, true, &signed()), None);
    }

    #[test]
    fn an_ad_hoc_signature_is_the_first_thing_reported() {
        let ad_hoc = Signature {
            ad_hoc: true,
            authority: None,
            ..signed()
        };
        assert!(!ad_hoc.is_durable());
        // Even from an installed bundle, because the signature is what a grant is filed against.
        let said = unstable(
            "/Applications/KalaReach.app/Contents/MacOS/kalareach-companion",
            true,
            &ad_hoc,
        )
        .expect("an ad-hoc signature is not stable");
        assert!(said.contains("ad-hoc signature"));
        assert!(said.contains("Install a signed build before granting anything."));
    }

    #[test]
    fn a_signature_nobody_read_establishes_nothing() {
        let unread = Signature::unread("it would not say");
        assert!(!unread.is_durable());
        let said = unstable("/Applications/K.app/Contents/MacOS/k", true, &unread)
            .expect("an unread signature is not stable");
        assert!(said.contains("could not be read"));
        assert!(said.contains("it would not say"));
    }

    #[test]
    fn a_bare_binary_has_no_identity_to_file_a_grant_under() {
        let path = "/Users/someone/work/build/kalareach-companion";
        assert!(!inside_bundle(path));
        let said = unstable(path, false, &signed()).expect("a bare binary is not stable");
        assert!(said.contains("not an application bundle"));
        assert!(said.contains("Install the application before granting anything."));
    }

    #[test]
    fn a_bundle_in_a_build_directory_is_replaced_by_the_next_build() {
        let path = "/Users/someone/work/target/debug/bundle/macos/KalaReach.app/Contents/MacOS/x";
        assert!(inside_bundle(path));
        let said = unstable(path, true, &signed()).expect("a build product is not stable");
        assert!(said.contains("inside a build directory"));
    }

    #[test]
    fn an_ad_hoc_signature_is_read_from_the_fields_that_say_so_and_not_from_the_path() {
        assert!(is_ad_hoc("Signature=adhoc\n"));
        assert!(is_ad_hoc(
            "CodeDirectory v=20400 size=448061 flags=0x20002(adhoc,linker-signed) hashes=1\n"
        ));
        assert!(
            !is_ad_hoc(
                "Executable=/Applications/adhoc/KalaReach.app/Contents/MacOS/k\nSignature size=4567\n"
            ),
            "a directory called adhoc is not a signature"
        );
        assert!(!is_ad_hoc(
            "Signature size=4567\nAuthority=Developer ID Application\n"
        ));
    }

    /// The platform's signing tool is asked about an executable and its answer is read, and an
    /// executable with no signature is reported as one nobody read.
    ///
    /// The executable is a small one this test copies and signs itself, in a temporary directory
    /// on the internal disk. What the product bounds is the tool's answer, and on a large binary
    /// on a slow volume the tool can take most of that bound just reading the file; a check that
    /// depended on how fast this machine's build volume is would say nothing about the reading.
    /// The control is the same executable with its signature taken off.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_signature_is_read_from_the_platform_and_an_unsigned_executable_is_not() {
        let scratch = tempfile::tempdir().expect("a directory on the internal disk");
        let signed = scratch.path().join("signed-tool");
        std::fs::copy("/usr/bin/true", &signed).expect("a copy of a small executable");
        let signing = signing_tool_within_its_bound(
            std::process::Command::new(SIGNING_TOOL)
                .args([
                    "--force",
                    "--sign",
                    "-",
                    "--identifier",
                    "to.kala.reach.signature-check",
                ])
                .arg(&signed),
        );
        assert!(
            signing.status.success(),
            "the copy is signed: {}",
            String::from_utf8_lossy(&signing.stderr)
        );
        let signature = read_signature(&signed.display().to_string());
        assert!(signature.read, "{:?}", signature.refusal);
        assert_eq!(
            signature.identifier.as_deref(),
            Some("to.kala.reach.signature-check"),
            "the identifier the signature seals is read from the tool's answer"
        );
        assert!(signature.ad_hoc, "a signature this machine made is ad hoc");
        assert_eq!(
            signature.authority, None,
            "and no authority stands behind it"
        );
        assert!(signature.valid, "the platform verifies what it sealed");

        let unsigned = scratch.path().join("unsigned-tool");
        std::fs::copy(&signed, &unsigned).expect("a second copy");
        let stripping = signing_tool_within_its_bound(
            std::process::Command::new(SIGNING_TOOL)
                .arg("--remove-signature")
                .arg(&unsigned),
        );
        assert!(
            stripping.status.success(),
            "the second copy's signature is taken off: {}",
            String::from_utf8_lossy(&stripping.stderr)
        );
        let signature = read_signature(&unsigned.display().to_string());
        assert!(
            !signature.read,
            "an executable with no signature is not read as signed: {signature:?}"
        );
        assert!(
            signature
                .refusal
                .as_deref()
                .is_some_and(|said| said.contains("not signed")),
            "and the tool's refusal is what the report says: {:?}",
            signature.refusal
        );
    }

    /// Runs the signing tool on this test's own fixture, giving it the bound the product gives the
    /// tool, and fails the test rather than waiting past it. A tool that did not answer is ended
    /// and given five seconds to be collected, and the failure says whether both happened.
    #[cfg(target_os = "macos")]
    fn signing_tool_within_its_bound(command: &mut std::process::Command) -> std::process::Output {
        let mut child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("the signing tool runs");
        let deadline = std::time::Instant::now() + SIGNING_BOUND;
        loop {
            match child
                .try_wait()
                .expect("the signing tool can be waited for")
            {
                // What it says for this small file is far less than a pipe holds, so it is read
                // once it has ended.
                Some(_) => return child.wait_with_output().expect("its answer is read"),
                None if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                None => {
                    let ended = child.kill().map_or_else(
                        |error| format!("ending it failed: {error}"),
                        |()| "it was ended".to_owned(),
                    );
                    let collect_by = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    let collected = loop {
                        match child.try_wait() {
                            Ok(Some(_)) => break "and collected".to_owned(),
                            Ok(None) if std::time::Instant::now() < collect_by => {
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            Ok(None) => break "and was still running 5 s later".to_owned(),
                            Err(error) => break format!("and collecting it failed: {error}"),
                        }
                    };
                    panic!(
                        "the signing tool did not answer within {SIGNING_BOUND:?}; {ended} \
                         {collected}"
                    );
                }
            }
        }
    }

    /// A platform with no signing tool reads no signature, and says why.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_platform_with_no_signing_tool_reads_no_signature() {
        let path = std::env::current_exe().expect("this test has a path");
        let signature = read_signature(&path.display().to_string());
        assert!(!signature.read);
        assert!(signature.refusal.is_some(), "{signature:?}");
    }

    #[test]
    fn the_report_always_says_what_it_did_not_establish() {
        let identity = read("to.kala.reach", "0.1.0", None);
        assert_eq!(identity.application_id, "to.kala.reach");
        assert!(identity.unverified.contains("cannot tell you a permission"));
        assert!(
            identity.unverified.contains("perform the operation"),
            "the ceiling is stated wherever the identity is shown"
        );
        assert_eq!(identity.host_build, None);
        assert!(
            identity.helper.unverified.contains("next time"),
            "the worker's reading says it is of one file at one moment"
        );
    }

    /// KR-REQ-03.28: the host this application is in contact with is named by its build and its
    /// environment, whether it is on this machine or paired from elsewhere, and none of it is read
    /// as a worker when there is no host.
    #[test]
    fn the_host_this_application_is_in_contact_with_is_named_by_its_build_and_environment() {
        let paired = contact(false, "build-7".to_owned(), "env-1".to_owned(), None);
        let identity = read("to.kala.reach", "0.1.0", Some(paired));
        assert_eq!(identity.host_build.as_deref(), Some("build-7"));
        assert_eq!(identity.host_environment.as_deref(), Some("env-1"));
        assert_eq!(identity.helper.status, HelperStatus::Elsewhere);

        let none = read("to.kala.reach", "0.1.0", None);
        assert_eq!(none.helper.status, HelperStatus::NoHost);
    }

    /// A regular file in a directory of the test's own, which a host could name.
    fn a_program(directory: &std::path::Path) -> String {
        let path = directory.join("kr-worker");
        std::fs::write(&path, b"a program").expect("a file");
        path.display().to_string()
    }

    /// KR-REQ-03.28: what a host names is a claim, so it is read only when it is an absolute path
    /// to a regular file. The sentence a paired host is sent in place of a path is not one.
    #[test]
    fn a_name_that_is_not_an_absolute_path_to_a_regular_file_is_not_read() {
        let scratch = tempfile::tempdir().expect("a directory");
        let program = a_program(scratch.path());
        assert_eq!(helper_refusal(&program), None, "a regular file is read");
        assert!(helper_refusal("").is_some(), "no name");
        assert!(helper_refusal("kr-worker").is_some(), "a relative name");
        // A relative name of a file that is there, where the case runs, is refused as well: the
        // host's working directory is not this application's, so the name means another file.
        assert!(
            std::path::Path::new("Cargo.toml").is_file(),
            "the case's premise: the package's own manifest is there to name"
        );
        assert!(
            helper_refusal("Cargo.toml").is_some(),
            "a relative name of a file that exists"
        );
        assert!(
            helper_refusal("[path withheld, 22 bytes]").is_some(),
            "what a paired host is sent instead of a path"
        );
        let directory = scratch.path().display().to_string();
        assert!(helper_refusal(&directory).is_some(), "a directory");
        let missing = scratch.path().join("absent").display().to_string();
        assert!(
            helper_refusal(&missing).is_some(),
            "a file that is not there"
        );
    }

    /// KR-REQ-03.28: a link is followed to the regular file it leads to, in the last part of the
    /// path and in a directory above it, and a link to a directory is no program.
    #[cfg(unix)]
    #[test]
    fn a_link_is_read_as_the_file_it_leads_to() {
        use std::os::unix::fs::symlink;
        let scratch = tempfile::tempdir().expect("a directory");
        let real = scratch.path().join("real");
        std::fs::create_dir(&real).expect("a directory");
        let program = a_program(&real);

        let link = scratch.path().join("worker-link");
        symlink(&program, &link).expect("a link");
        let link = link.display().to_string();
        assert_eq!(helper_refusal(&link), None);
        assert_eq!(stamp_of(&link), stamp_of(&program));
        assert!(stamp_of(&link).is_some());

        let parent = scratch.path().join("parent-link");
        symlink(&real, &parent).expect("a link");
        let through = parent.join("kr-worker").display().to_string();
        assert_eq!(helper_refusal(&through), None);
        assert_eq!(stamp_of(&through), stamp_of(&program));

        let parent = parent.display().to_string();
        assert!(helper_refusal(&parent).is_some(), "a link to a directory");
        assert_eq!(stamp_of(&parent), None, "a directory has no stamp");
    }

    /// Waits, by looking, until the file system's clock has moved past `after`: the time of change
    /// of a file is the clock's, and a clock that moves in steps of several milliseconds would give
    /// two changes in a row the same time.
    #[cfg(unix)]
    fn until_the_clock_moves_past(directory: &std::path::Path, after: (i64, i64)) {
        use std::os::unix::fs::MetadataExt;
        let tick = directory.join("tick");
        for round in 0..50_000_000_u64 {
            std::fs::write(&tick, round.to_le_bytes()).expect("a file");
            let found = std::fs::metadata(&tick).expect("its record");
            if (found.ctime(), found.ctime_nsec()) > after {
                return;
            }
        }
        panic!("the file system's clock did not move");
    }

    /// KR-REQ-03.28: a file rewritten in place, with its length and its time of modification put
    /// back, is not the file that was looked at: the time of its change cannot be put back.
    #[cfg(unix)]
    #[test]
    fn a_file_rewritten_with_its_modification_time_put_back_is_not_the_one_looked_at() {
        use std::io::Write as _;
        let scratch = tempfile::tempdir().expect("a directory");
        let path = scratch.path().join("kr-worker");
        std::fs::write(&path, b"AAAAAAAA").expect("a file");
        let name = path.display().to_string();
        let before = stamp_of(&name).expect("a regular file has a stamp");
        let modified = std::fs::metadata(&path)
            .and_then(|found| found.modified())
            .expect("its time of modification");
        until_the_clock_moves_past(scratch.path(), before.changed);

        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("the file opens");
        file.write_all(b"BBBBBBBB").expect("the file is rewritten");
        file.set_modified(modified).expect("the time is put back");
        drop(file);

        let after = stamp_of(&name).expect("a regular file has a stamp");
        assert_eq!(
            (before.object, before.length, before.modified),
            (after.object, after.length, after.modified),
            "everything a rewrite can put back is back"
        );
        assert_ne!(before, after, "the time of change is not");
    }

    /// KR-REQ-03.28: a link pointed at another file, or a link in a directory above the file
    /// pointed at another directory, is another file even when the other one is a copy.
    #[cfg(unix)]
    #[test]
    fn a_link_pointed_at_a_copy_is_not_the_file_that_was_looked_at() {
        use std::os::unix::fs::symlink;
        let scratch = tempfile::tempdir().expect("a directory");
        let first = scratch.path().join("first");
        let second = scratch.path().join("second");
        for directory in [&first, &second] {
            std::fs::create_dir(directory).expect("a directory");
            a_program(directory);
        }
        let file_link = scratch.path().join("file-link");
        symlink(first.join("kr-worker"), &file_link).expect("a link");
        let directory_link = scratch.path().join("directory-link");
        symlink(&first, &directory_link).expect("a link");
        let by_file = file_link.display().to_string();
        let by_directory = directory_link.join("kr-worker").display().to_string();
        let (file_before, directory_before) = (stamp_of(&by_file), stamp_of(&by_directory));
        assert!(file_before.is_some() && directory_before.is_some());

        // A link replaced by rename, so that it is never absent.
        let repoint = |link: &std::path::Path, target: std::path::PathBuf| {
            let next = link.with_extension("next");
            symlink(target, &next).expect("a link");
            std::fs::rename(&next, link).expect("the link is replaced");
        };
        repoint(&file_link, second.join("kr-worker"));
        repoint(&directory_link, second);
        assert_ne!(stamp_of(&by_file), file_before);
        assert_ne!(stamp_of(&by_directory), directory_before);
    }

    /// KR-REQ-03.28: a signature is read of a file that is the same before the signing tool runs
    /// and after it, and of no other. A file that cannot be looked at is not run through the tool
    /// at all, and a file that moved or went while it ran is not read.
    #[test]
    fn a_signature_is_read_only_of_a_file_that_is_the_same_before_and_after() {
        use std::cell::Cell;
        let ran = Cell::new(0_u32);
        let tool = |_: &str| {
            ran.set(ran.get() + 1);
            signed()
        };

        let same = |_: &str| Some(1_u8);
        assert_eq!(observed("/a/kr-worker", &same, &tool), signed());
        assert_eq!(ran.get(), 1);

        let looks = Cell::new(0_u8);
        let moving = |_: &str| {
            looks.set(looks.get() + 1);
            Some(looks.get())
        };
        let moved = observed("/a/kr-worker", &moving, &tool);
        assert!(!moved.read, "{moved:?}");
        assert!(
            moved
                .refusal
                .as_deref()
                .is_some_and(|said| said.contains("changed while")),
            "{:?}",
            moved.refusal
        );
        assert_eq!(ran.get(), 2, "the tool ran, and its answer was not kept");

        ran.set(0);
        let nothing = |_: &str| None::<u8>;
        let unlooked = observed("/a/kr-worker", &nothing, &tool);
        assert!(!unlooked.read, "{unlooked:?}");
        assert_eq!(ran.get(), 0, "no tool runs on a file nobody could look at");

        let looks = Cell::new(0_u8);
        let vanishing = |_: &str| {
            looks.set(looks.get() + 1);
            (looks.get() == 1).then_some(1_u8)
        };
        let gone = observed("/a/kr-worker", &vanishing, &tool);
        assert!(!gone.read, "{gone:?}");
        assert_eq!(ran.get(), 1);
    }

    /// KR-REQ-03.28: the worker's identity is stable only when its signature was read, verified,
    /// is not ad hoc, has an authority behind it, and names the team this application's names. Two
    /// signatures that name no team are not the same team.
    #[test]
    fn a_worker_is_stable_only_when_it_is_signed_by_the_applications_team() {
        let path = "/opt/kalareach/bin/kr-worker";
        let own = signed();
        assert_eq!(helper_verdict(path, &own, &signed()), None);

        // A verdict that says nothing is an empty sentence, which none of the sentences below is
        // found in: a worker that is wrongly called stable fails the assertion that names it.
        let said = |own: &Signature, helper: &Signature| {
            helper_verdict(path, own, helper).unwrap_or_default()
        };
        let other_team = Signature {
            team: Some("ZZZZZ99999".to_owned()),
            ..signed()
        };
        assert!(said(&own, &other_team).contains("ZZZZZ99999"));
        let ad_hoc = Signature {
            ad_hoc: true,
            authority: None,
            team: None,
            ..signed()
        };
        assert!(said(&own, &ad_hoc).contains("ad-hoc"));
        let no_authority = Signature {
            authority: None,
            ..signed()
        };
        assert!(said(&own, &no_authority).contains("ad-hoc"));
        let unverified = Signature {
            valid: false,
            ..signed()
        };
        assert!(said(&own, &unverified).contains("did not verify"));
        let unread = Signature::unread("it would not say");
        assert!(said(&own, &unread).contains("it would not say"));
        assert!(said(&ad_hoc, &signed()).contains("own signature"));

        let teamless = Signature {
            team: None,
            ..signed()
        };
        assert!(
            said(&own, &teamless).contains("team"),
            "a team on one side only"
        );
        assert!(
            said(&teamless, &teamless).contains("team"),
            "no team on either side is not the same team"
        );
    }

    /// KR-REQ-03.28: where neither signature could be read, as on a platform with no signing
    /// tool, the worker's verdict says that the worker's could not be read and why, and does not
    /// blame this application's own signature, which could not be read there either and which the
    /// page does not show.
    #[test]
    fn an_unread_worker_signature_is_reported_before_the_applications_own() {
        let path = "/opt/kalareach/bin/kr-worker";
        let refusal = "this platform has no signing tool this application reads";
        let said = helper_verdict(
            path,
            &Signature::unread(refusal),
            &Signature::unread(refusal),
        )
        .unwrap_or_default();
        assert!(
            said.contains(&format!(
                "The signature on {path} could not be read: {refusal}"
            )),
            "{said}"
        );
        assert!(!said.contains("own signature"), "{said}");
    }

    /// KR-REQ-03.28: only the file that a host on this machine names is read, through the one
    /// reader, and the verdict is the one the signatures give. A host that is paired from
    /// elsewhere, one that names nothing, one that names no path and no host at all cause no read,
    /// even when a paired host's reply holds the path of a file that is here.
    #[test]
    fn only_the_file_a_host_on_this_machine_names_is_read() {
        use std::cell::RefCell;
        let scratch = tempfile::tempdir().expect("a directory");
        let program = a_program(scratch.path());
        let own = signed();
        let asked = RefCell::new(Vec::<String>::new());
        let reading = |team: &'static str| {
            let asked = &asked;
            move |path: &str| {
                asked.borrow_mut().push(path.to_owned());
                Signature {
                    team: Some(team.to_owned()),
                    ..signed()
                }
            }
        };
        let named = |owner: bool, worker: Option<&str>| {
            contact(
                owner,
                "build-7".to_owned(),
                "env-1".to_owned(),
                worker.map(str::to_owned),
            )
        };

        for (host, status) in [
            (None, HelperStatus::NoHost),
            (Some(named(false, Some(&program))), HelperStatus::Elsewhere),
            (Some(named(true, None)), HelperStatus::NotReported),
            (
                Some(named(true, Some("[path withheld, 22 bytes]"))),
                HelperStatus::Refused,
            ),
        ] {
            let helper = helper_of(host.as_ref(), &own, &reading("ABCDE12345"));
            assert_eq!(helper.status, status);
            assert!(!helper.stable, "{status:?}");
            assert_eq!(helper.signature, None, "{status:?}");
            assert!(helper.unverified.contains("next time"));
        }
        assert!(
            asked.borrow().is_empty(),
            "no file was read: {:?}",
            asked.borrow()
        );

        let host = named(true, Some(&program));
        let same_team = helper_of(Some(&host), &own, &reading("ABCDE12345"));
        assert_eq!(asked.borrow().as_slice(), std::slice::from_ref(&program));
        assert_eq!(same_team.status, HelperStatus::Named);
        assert_eq!(same_team.program.as_deref(), Some(program.as_str()));
        assert!(same_team.stable, "{:?}", same_team.note);

        let other_team = helper_of(Some(&host), &own, &reading("ZZZZZ99999"));
        assert_eq!(other_team.status, HelperStatus::Named);
        assert!(!other_team.stable);
        assert!(
            other_team
                .note
                .is_some_and(|said| said.contains("ZZZZZ99999"))
        );
        assert_eq!(asked.borrow().len(), 2);
    }

    /// A copy of a small executable that this test signed ad hoc, in the test's own directory.
    #[cfg(target_os = "macos")]
    fn a_copy_signed_here(directory: &std::path::Path, name: &str) -> std::path::PathBuf {
        let copy = directory.join(name);
        std::fs::copy("/usr/bin/true", &copy).expect("a copy of a small executable");
        let signing = signing_tool_within_its_bound(
            std::process::Command::new(SIGNING_TOOL)
                .args([
                    "--force",
                    "--sign",
                    "-",
                    "--identifier",
                    "to.kala.reach.worker-check",
                ])
                .arg(&copy),
        );
        assert!(
            signing.status.success(),
            "the copy is signed: {}",
            String::from_utf8_lossy(&signing.stderr)
        );
        copy
    }

    /// KR-REQ-03.28: the platform's own tool reads what the host names. A worker signed on this
    /// machine is ad hoc and not a stable identity, one with its signature taken off is not read,
    /// and one with a byte appended or a byte of its code changed does not verify.
    ///
    /// The files are copies of a small executable that this test makes and signs in its own
    /// directory, and the path goes through the same selection a host's answer does.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_worker_signed_here_or_unsigned_or_changed_is_not_a_stable_identity() {
        let scratch = tempfile::tempdir().expect("a directory on the internal disk");
        let own = signed();
        let judged = |path: &std::path::Path| {
            let host = contact(
                true,
                "build-7".to_owned(),
                "env-1".to_owned(),
                Some(path.display().to_string()),
            );
            helper_of(Some(&host), &own, &read_signature)
        };

        let ad_hoc = a_copy_signed_here(scratch.path(), "worker-ad-hoc");
        let helper = judged(&ad_hoc);
        let signature = helper.signature.as_ref().expect("the file was read");
        assert!(signature.read && signature.valid, "{signature:?}");
        assert!(signature.ad_hoc, "a signature this machine made is ad hoc");
        assert!(!helper.stable);
        assert!(
            helper
                .note
                .as_deref()
                .is_some_and(|said| said.contains("ad-hoc")),
            "{:?}",
            helper.note
        );

        let unsigned = scratch.path().join("worker-unsigned");
        std::fs::copy(&ad_hoc, &unsigned).expect("a second copy");
        let stripping = signing_tool_within_its_bound(
            std::process::Command::new(SIGNING_TOOL)
                .arg("--remove-signature")
                .arg(&unsigned),
        );
        assert!(stripping.status.success(), "the signature is taken off");
        let helper = judged(&unsigned);
        assert!(!helper.stable);
        assert!(
            helper.signature.as_ref().is_some_and(|found| !found.read),
            "{:?}",
            helper.signature
        );

        let appended = scratch.path().join("worker-appended");
        std::fs::copy(&ad_hoc, &appended).expect("a third copy");
        let mut bytes = std::fs::read(&appended).expect("the copy reads");
        bytes.push(0);
        std::fs::write(&appended, &bytes).expect("a byte is appended");
        let changed = scratch.path().join("worker-changed");
        std::fs::copy(&ad_hoc, &changed).expect("a fourth copy");
        let mut bytes = std::fs::read(&changed).expect("the copy reads");
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xff;
        std::fs::write(&changed, &bytes).expect("a byte is changed");
        for path in [&appended, &changed] {
            let helper = judged(path);
            let signature = helper
                .signature
                .as_ref()
                .expect("a signature was asked for");
            assert!(
                !(signature.read && signature.valid),
                "{path:?} must not verify: {signature:?}"
            );
            assert!(!helper.stable, "{path:?}");
        }
    }

    /// KR-REQ-03.29: only the operating system named macOS is macOS, so the page shows a macOS
    /// permission card on no other platform, and a name this application does not know is `other`.
    #[test]
    fn only_macos_is_named_macos() {
        assert_eq!(Platform::of("macos"), Platform::Macos);
        assert_eq!(Platform::of("linux"), Platform::Linux);
        assert_eq!(Platform::of("windows"), Platform::Windows);
        for other in ["ios", "android", "freebsd", "darwin", "macOS", ""] {
            assert_eq!(Platform::of(other), Platform::Other, "{other:?}");
        }
    }

    /// KR-REQ-03.29: the identity tells the page which platform this process runs on, in the words
    /// the page reads, and what it says is what this build was compiled for.
    #[test]
    fn the_identity_names_the_platform_this_process_runs_on() {
        let identity = read("to.kala.reach", "0.1.0", None);
        let said = serde_json::to_value(&identity).expect("the identity serialises");
        let expected = if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else {
            "other"
        };
        assert_eq!(said["platform"], expected);
    }
}
