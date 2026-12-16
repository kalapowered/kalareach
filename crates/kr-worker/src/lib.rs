//! The KalaReach session worker.
//!
//! One worker owns one terminal session for the whole of its life: the pseudo-terminal, the root
//! shell it launched, the canonical geometry, the single input lease, the retained output every
//! attachment reads from, and the private journal its receipts live in. Nothing else writes those.
//! That is what lets the control daemon restart, or crash, without touching a running shell.
//!
//! | Module | What it owns |
//! | --- | --- |
//! | [`acp`] | The client for an agent that speaks the Agent Client Protocol: handshake, session check, prompts, cancel, frame limits and refusals |
//! | [`action`] | Section 9's action model: freshness windows, de-duplication, cancellation, observation and the host time contract |
//! | [`application`] | What a session's application is doing: what holds its terminal, and what its agents wait for |
//! | [`attachments`] | Attachments, geometry ownership and succession |
//! | [`attention_source`] | This session's attention records, as the environment's attention store reads them |
//! | [`description_facts`] | What this session was doing, as the control daemon's descriptions read it |
//! | [`broker`] | The trusted broker: agent processes, grants, decoding trust, action tokens, the gateway, the local listener and volatile-native mode |
//! | [`default_shell`] | The shell a session starts when its create request names none |
//! | [`diagnostics`] | What the worker says to its own standard error, written by a thread of its own so that no pass and no stop waits on it |
//! | [`desktop`] | The desktop a session runs on, whether it is still there, and what may be done on it |
//! | [`environment`] | The root shell's environment: what is inherited, what is replaced, what is refused |
//! | [`fence`] | The root editor's fence and detach machine, driven against the real clock and the real bridge |
//! | [`history`] | Retained output: a resident window, an indexed spool and explicit gaps |
//! | [`history_filter`] | The one host-side filter every history and derived-content surface shares |
//! | [`input`] | The single input lease, its epochs and paste-delimiter framing |
//! | [`journal`] | The private receipt journal: acceptance, dispatch markers, de-duplication and retention |
//! | [`lifecycle`] | What a live session is watched for: the root shell's exit, its desktop, and what it owns |
//! | [`notices`] | What the worker saw of its session's own work, queued until its journal has taken it |
//! | [`output`] | Fan-out with bounded per-attachment queues and explicit resynchronisation |
//! | [`output_times`] | When retained output was produced: intervals of the output's cursors and the instant each began |
//! | [`privacy`] | Privacy mode: the generation, the four things it asks of every subsystem, and what it keeps |
//! | [`persistence`] | The durability contract: commit points, per-store declarations, the journal-fault seam, the outbox, retention and migrations |
//! | [`ownership`] | Which processes a session owns, and how much of that the host can account for |
//! | [`paste_path`] | The batch that pastes the path of an uploaded file: its quoting and its framing |
//! | [`peer_check`] | What a Windows worker's own check of its host found, carried to its ready report |
//! | [`plugin_runtime`] | The link that registers the bindings' components with the plugin runtime, and asks the control daemon for it when one is wanted |
//! | [`projection`] | The canonical grid, the filtered stream and the presentation a terminal is served |
//! | [`render`] | Turning a side-effect-free restoration into terminal bytes |
//! | [`pty`] | The pseudo-terminal, created before the root shell, and the shell it runs |
//! | [`questions`] | The question ledger: what an agent asks, and what a person answers |
//! | [`recovery`] | The frozen copies a view that lost its place reads its state out of, page by page |
//! | [`session`] | The session: lifecycle, the serial order every change shares, and closure |
//! | [`snapshot`] | The projection a client holds: snapshots, bounded row pages, deltas and resets |
//! | `windows` | What only Windows has: the pseudo-console, the session job object and the console interrupt |
//! | [`runtime`] | The reader, the writer, the recogniser timer, the supervision and the closure sequence |
//! | [`service`] | The private endpoint: the handshake, the challenge and the method dispatch |
//! | [`error`] | The failures above, each mapped to one stable protocol error code |

// A line to the standard error is written by the thread of `diagnostics`, which no pass, no session
// call and no runtime waits for. `eprintln!` writes where it is called, and waits for a standard
// error that has stopped draining, or panics at one that refuses the write; `dbg!` does the same.
// The worker's own program, a different crate, holds itself to the same rule, except for the one
// line every worker says at its start, which it writes where it is said. A call of
// `std::io::stderr()` is the route those two lints do not see, and this package's clippy.toml
// refuses it: the writer of `diagnostics` and the cases that fill a pipe to the last byte allow it,
// each with its reason beside it.
#![deny(clippy::print_stderr, clippy::dbg_macro)]

pub mod acp;
pub mod action;
#[cfg(target_os = "linux")]
mod adopted;
pub mod application;
pub mod attachments;
pub mod attention_fence;
pub mod attention_source;
pub mod broker;
pub mod command_records;
pub mod config;
pub mod daemon_link;
pub mod default_shell;
pub mod description_facts;
pub mod desktop;
pub mod diagnostics;
pub mod environment;
pub mod error;
pub mod external;
pub mod fence;
mod helper;
pub mod history;
pub mod history_filter;
mod inheriting;
pub mod input;
pub mod input_domain;
pub mod input_lane;
pub mod input_room;
pub mod journal;
pub mod launch_surface;
pub mod lifecycle;
pub mod local_gate;
pub mod metrics;
pub mod notices;
pub mod output;
pub mod output_times;
pub mod owned_writer;
pub mod ownership;
pub mod paste_path;
pub mod peer_check;
pub mod persistence;
pub mod plugin_decoding;
#[cfg(feature = "testing")]
pub mod plugin_link_trace;
pub mod plugin_observation;
pub mod plugin_runtime;
pub mod privacy;
pub mod production;
pub mod projection;
pub mod pty;
pub mod published;
pub mod questions;
pub mod recovery;
pub mod render;
pub mod runtime;
pub mod service;
pub mod session;
pub mod session_group;
pub mod signals;
pub mod snapshot;
pub mod testing;
pub mod trace;
pub mod windows;

pub use crate::error::{Result, WorkerError};

/// The build identifier a worker gives: its program name and its release.
///
/// It goes in the worker's hello to the control daemon and in its answer to every hello. A worker
/// of an installed release names that release, `kr-worker/0.2.0+4254aa6e62e5`, which is how a
/// reader tells the release a session runs; any other names this crate's own version.
///
/// # Panics
///
/// Never: the text is a fixed name and a release checked when it was read.
#[must_use]
pub fn build_id() -> kr_protocol::ids::BuildId {
    let release = kr_ipc::install::this_process().map_or(env!("CARGO_PKG_VERSION"), |running| {
        running.stated_release(env!("CARGO_PKG_VERSION"))
    });
    kr_protocol::ids::BuildId::new(format!("kr-worker/{release}"))
        .expect("a fixed name and a release are a well-formed build identifier")
}
