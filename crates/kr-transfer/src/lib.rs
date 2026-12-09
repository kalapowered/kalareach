//! The KalaReach transfer service.
//!
//! One reusable service moves bytes into and out of an execution environment, and every client
//! uses it: the command line, the desktop and mobile applications, an adapter that needs a staged
//! image, and anything else that speaks the protocol. There is no graphical half; the graphical
//! clients are callers like any other.
//!
//! ```text
//! upload.begin ─▶ upload.chunk ─▶ upload.finish ─▶ attachment handle
//!        │              │               │                   │
//!        │              │               │                   ├─▶ agent.draft.add_attachment
//!        │              │               │                   │        (a separate action)
//!        │              │               │                   └─▶ download.begin ─▶ download.chunk
//!        └──────────────┴── upload.status ──── resume, or resolve a lost reply
//! ```
//!
//! | Module | What it owns |
//! | --- | --- |
//! | [`authority`] | Opened directory and object handles, the no-escape policy, identity checks |
//! | [`filesystem`] | Which filesystem a recorded directory is on, and the one rule that settles a record against the directory found where it was recorded |
//! | [`staging`] | The environment's private staging area and the names payloads are stored under |
//! | [`store`] | `transfers.sqlite`: uploads, the per-chunk journal, snapshots, drafts, grants |
//! | [`prompt_markers`] | `prompt-markers.sqlite3`: which files a prompt carried to a session, under which privacy generation and when, and the restart fence over what a restart-bound start found |
//! | [`revisions`] | `draft-revisions.sqlite3`: the binding revision each draft that names an application was written under |
//! | [`service`] | Uploads, attachment handles, drafts, read grants, recovery and expiry sweeps |
//! | [`download`] | Immutable sources, bounded snapshots, and the client's verified publish |
//! | [`preview`] | The bounded image decoder |
//! | [`chunks`] | The attachment-chunk stream, which is how a 1 MiB chunk travels |
//! | [`clock`] | The clock expiries are measured on |
//! | [`error`] | The failures above, each mapped to one stable protocol error code |
//! | `inheritance` (private; its items are re-exported) | Which entries of a directory's access-control list a copy staged inside a directory made there does not receive, and the read of the directory a file would be published into |
//!
//! Two more modules, each private to this crate and each compiled on one platform alone, own what
//! that platform says about an opened object's access-control list and the account it belongs to.
//! The Apple one also reads the volume an opened directory is on, and the Windows one reads the
//! volume's serial number and removes a file of a tree through the file's own handle. They are the
//! only code here that leaves safe Rust.
//!
//! ## What a handle is, and is not
//!
//! `upload.finish` returns an [`kr_protocol::transfer::AttachmentHandle`]: an opaque,
//! environment-bound identity with the verified size and digest of the bytes behind it. It is never
//! a client-supplied absolute host path, and it is never interchangeable across environments, so a
//! Windows path and a WSL path stay separate rather than aliasing. An adapter whose insertion
//! method needs the agent to open the file asks for an
//! [`kr_protocol::transfer::AttachmentReadGrant`] over that one file; nothing widens a sandbox and
//! nothing puts an upload inside a repository.
//!
//! ## What is separate from what
//!
//! Transfer, storage, insertion and submission are four actions with four records. A completed
//! upload survives a failed insertion, a draft survives a lost connection, and only upstream
//! evidence makes an attachment accepted by an agent. Section 12 requires that separation; here it
//! is four methods and four rows rather than a convention.
//!
//! ## What this does not promise
//!
//! Handle-based resolution removes path-resolution races. It does not make a file private from
//! another process running as the same operating-system user: such a process can open and write an
//! authorised file, and nothing in this crate prevents it. Where immutability is the requirement,
//! as it is for a download, the host stages its own copy and verifies it rather than trusting an
//! open handle.

pub mod authority;
pub mod chunks;
pub mod clock;
pub mod download;
pub mod error;
pub mod filesystem;
pub mod host_open;
mod inheritance;
pub mod preview;
pub mod prompt_markers;
pub mod revisions;
pub mod service;
pub mod staging;
pub mod store;

/// Whether an open Apple file carries an access-control list, and which volume an open directory
/// is on.
///
/// The platform's list and the volume's UUID are reachable only through a descriptor and only
/// through its own interface, which is why this module is allowed to leave safe Rust and nothing
/// else on this platform is.
#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "asking a descriptor for its access-control list or for its volume's UUID is a call \
              into the platform's own interface, which has no safe binding; the calls are made \
              here and nowhere else"
)]
mod apple;

/// What an open Windows file's access-control list says, how one is written back, removal of a
/// file through its own handle, the path an open directory's handle reports, and the serial number
/// of the volume a handle is on.
///
/// Every file on this platform carries a list, reachable only through the platform's own
/// interface; removing a file through its handle is two calls into `kernel32`, and reading the
/// path a handle holds or the volume it is on is one more each. That is why this module is allowed
/// to leave safe Rust and nothing else on this platform is.
#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "reading and writing an opened object's access-control list, removing a file through \
              its own handle, and reading the path a handle holds or the volume it is on, are \
              calls into the platform's own interface, which has no safe binding; the calls are \
              made here and nowhere else"
)]
mod windows;

#[cfg(target_os = "macos")]
pub use crate::apple::AppleAcl;
pub use crate::authority::{
    AccessControl, AuthorisedDirectory, AuthorisedFile, Escape, FileOwner, MountId, ObjectIdentity,
    ObjectPolicy, Privacy, RelativeName, identity_from_wire, wire_identity,
};
#[cfg(unix)]
pub use crate::authority::{
    ChainStop, MAX_CLIMB, StartDirectory, dir_from_descriptor, identity_chain_from,
    open_start_directory,
};
pub use crate::clock::{BootReading, Clock, ManualClock, Reading, SystemClock};
pub use crate::download::{DownloadWriter, publish_transfer};
pub use crate::error::{Result, TransferError};
pub use crate::filesystem::{FilesystemId, RecordedIdentity, Settled};
#[cfg(windows)]
pub use crate::inheritance::read_destination_directory;
pub use crate::inheritance::{
    DestinationDirectory, classify_destination_directory, classify_destination_list,
    non_propagating_entries,
};
pub use crate::service::{
    Recovery, RetainEverything, RetainedOutcome, SessionRetention, Sweep, TransferService,
};
pub use crate::staging::{StagingArea, StorageName};
pub use crate::store::{Limits, Noting, Store};
#[cfg(windows)]
pub use crate::windows::{
    AclEntry, Sid, WindowsAcl, account_named, read_access_control, set_access_control,
};
