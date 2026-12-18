//! The KalaReach native client library.
//!
//! One client library serves the CLI, the desktop and mobile applications and anything else that
//! talks to a host. It connects over local IPC or over iroh, performs the connection handshake,
//! multiplexes the protocol's stream kinds, and keeps the bookkeeping the protocol requires:
//! request correlation, action identifiers, receipts, event cursors and the connection's action
//! window.
//!
//! # What the registry decides
//!
//! Every call goes through `kr-protocol`'s method registry rather than around it. [`Session::read`]
//! refuses a method the registry marks as a mutation, [`Session::mutate`] refuses a read, and a
//! mutation carries the freshness its entry demands. A client cannot reach an effect the registry
//! does not list, and cannot present a request shape the host would have to reject.
//!
//! # Modules
//!
//! | Module | What it holds |
//! | --- | --- |
//! | [`answers`] | Answers kept on this device while the host cannot be reached, and what a reconnect makes of them |
//! | [`sends`] | The action identifiers a kept answer went out under, so a reconnect can ask the host what became of each |
//! | [`chunks`] | Where one transfer's chunks travel: the attachment-chunk lane, which never shares the control connection |
//! | [`transport`] | The shape both transports share, and the iroh connection |
//! | [`tunnel`] | An HTTP `CONNECT` tunnel through the host's proxy, for a connection that is not HTTP itself |
//! | [`viewport`] | The clipped window onto the canonical grid, and the presentation switch |
//! | [`controls`] | What a client shows, and what it lets a person invoke |
//! | [`drafts`] | Drafts this device owns, and the attachment that only presents one |
//! | [`ipc`] | The local socket or named pipe, with the host-stamped freshness context |
//! | [`mailbox_reader`] | One pass of reading one's own mailbox: what an item has to pass to be taken, and what is written down before the service is told |
//! | [`pairing`] | Pairing from a device's side: the room socket, the invitation reader, both candidate modes, the paired hosts and the owner's confirmations |
//! | [`projection`] | The screen a projected client holds, and the renderer that draws it |
//! | [`session`] | Requests, receipts, events and the action window |
//! | `session_export` | With the `terminal` feature: a closed session's retained output, composed into the document `kr export` writes and the host's backup packs |
//! | [`mod@shown`] | The one type of text a diagnostic may show, and the only ways input becomes it |
//! | [`sync`] | Encrypted settings sync, its compare-and-swap client and its privacy hook |
//! | [`cursors`] | Cursors, receipts and the order state is restored in |
//! | [`reconnect`] | The reconnect loop and what it refuses to carry across |
//! | [`recovery`] | The recovery seed, its kit, the bundle at its locator and what a restore puts back |
//! | [`retry`] | What a failure means for the request, and what it means for the person |
//! | [`services`] | Replaceable service clients and the null implementation |
//! | [`uploads`] | One upload, from a local file to a verified attachment handle |
//!
//! # What this crate does not do
//!
//! It holds no terminal state and no authority. It carries requests to a host and answers back,
//! and it knows which of its own actions are unresolved. Everything a request means belongs to the
//! host.

#![forbid(unsafe_code)]

pub mod answers;
pub mod attempt;
pub mod chunks;
pub mod controls;
pub mod cursors;
pub mod drafts;
pub mod error;
pub mod input;
pub mod ipc;
pub mod mailbox_reader;
pub mod ordered;
pub mod organisation;
pub mod pairing;
// The module documents itself. A doc comment here as well would be joined to its own, and the links
// in that would then be read from this crate's root, where they name nothing.
pub mod projection;
pub mod reconnect;
pub mod recovery;
pub mod retry;
pub mod sends;
pub mod services;
pub mod session;
#[cfg(feature = "terminal")]
pub mod session_export;
pub mod shown;
pub mod sync;
pub mod transport;
pub mod tunnel;
pub mod uploads;
pub mod viewport;
#[cfg(unix)]
pub mod writers;
mod wss;

pub use error::{ClientError, Result};
pub use session::{
    Answering, LaunchCommandsRead, LaunchSurfaceRead, Session, SessionImagesRead, Settled,
};
pub use shown::{IoFault, Plain, Said, Shown};
// The proxy a login is for, the login the daemon is given and the kind of a proxy's refusal that a
// request's error carries, which the command line names through this crate and not through the
// transport's.
pub use kr_transport::config::ProxyUrl;
pub use kr_transport::proxy::{ProxyCredential, ProxyLoginKind, proxy_login_kind};
// The clock that counts a computer's sleep, which the command line reads the one deadline of a wait
// on, named through this crate and not through the transport's.
pub use kr_transport::clock::{ContinuousClock, ContinuousInstant, SystemContinuousClock};

#[cfg(test)]
mod tests {
    use kr_protocol::projection::{ProjectionEvent, ProjectionReset, ProjectionResetReason};
    use kr_protocol::scalars::U64;

    /// KR-REQ-13.08: a client with no local terminal holds a host's projection with the same code
    /// as every other client. Only painting a screen into a terminal needs the terminal feature.
    #[test]
    fn a_client_without_a_local_terminal_holds_a_projected_screen() {
        let mut projection = crate::projection::Projection::new();
        assert!(
            projection.screen().is_none(),
            "nothing is held before a snapshot"
        );
        let applied = projection.apply(ProjectionEvent::Reset(ProjectionReset {
            projection_generation: U64::new(3),
            cursor: U64::new(0),
            reason: ProjectionResetReason::Attached,
            window_revision: U64::ZERO,
        }));
        assert_eq!(
            applied,
            crate::projection::Applied::Reset(ProjectionResetReason::Attached)
        );
        assert!(
            projection.screen().is_none(),
            "a reset waits for its snapshot"
        );
    }
}
