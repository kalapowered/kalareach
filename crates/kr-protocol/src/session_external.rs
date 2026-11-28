//! A program a session's worker starts outside the session's job, and the method that asks for it.
//!
//! A session's processes end with it: the job that holds them ends them when the session closes.
//! A browser or a simulator a person wants to keep after the session is not one of them, so the
//! local owner asks the session's worker to start it outside the job, and the worker records it as
//! an external resource. The closure never ends it. It lists it among the surviving resources, as
//! the kind [`EXTERNAL_KIND`], for as long as it runs.
//!
//! * **Only the person at this machine asks.** The registry takes the local socket alone, the
//!   command refuses to run inside a session, and the worker asks the kernel whether the caller is
//!   inside the session and refuses it if it is, or if that cannot be established. A process of
//!   this account that is not in the session can still ask another session's worker directly: the
//!   operating system's account is the boundary, as everywhere else in this protocol.
//! * **Only where a desktop is shared.** A worker bound to the person's desktop starts it on that
//!   desktop. A headless worker has a desktop of its own, which nobody sees, and refuses, as does
//!   a worker on a platform whose sessions are not held by a job.
//! * **It holds nothing of the session.** The program gets none of the worker's handles, the null
//!   device for its standard streams, and an environment that holds no variable of the worker's own
//!   and none that names a session. It starts in the folder of its own executable.
//! * **The record names the process, not how it was started.** The detail of the closure's entry is
//!   the base name of the executable, the process identifier and the start the kernel recorded.
//!   No argument, environment, directory or path is kept.
//! * **A worker that dies takes the record with it.** Nothing is stored for the resource beyond one
//!   fixed statement in the session's record of what could not be established, so a closure made
//!   after the worker died cannot list the resource and says its coverage is incomplete.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::identity::ProcessStartIdentity;
use crate::ids::SessionId;

/// The longest path of the program a request names, in bytes.
pub const MAX_EXTERNAL_PROGRAM_BYTES: usize = 4096;

/// How many arguments a request may carry.
pub const MAX_EXTERNAL_ARGUMENTS: usize = 32;

/// The longest argument a request may carry, in bytes.
pub const MAX_EXTERNAL_ARGUMENT_BYTES: usize = 4096;

/// The longest base name of an executable the answer keeps, in bytes.
pub const MAX_EXTERNAL_NAME_BYTES: usize = 255;

/// Parameters of `session.external.start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionExternalStartParams {
    /// The session whose worker starts the program.
    pub session_id: SessionId,
    /// The absolute path of the program, at most [`MAX_EXTERNAL_PROGRAM_BYTES`] bytes.
    pub program: String,
    /// Its arguments, at most [`MAX_EXTERNAL_ARGUMENTS`], each at most
    /// [`MAX_EXTERNAL_ARGUMENT_BYTES`] bytes. They are not recorded.
    pub arguments: Vec<String>,
}

/// The result of `session.external.start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionExternalStartResult {
    /// The session.
    pub session_id: SessionId,
    /// The process that was started and the start the kernel recorded for it. It is the only way
    /// the person is told which process to end, since the closure's detail is shown withheld.
    pub process: ProcessStartIdentity,
    /// The base name of its executable, at most [`MAX_EXTERNAL_NAME_BYTES`] bytes.
    pub name: String,
}
