//! How one command of a session ended, as the session's worker answers a caller that waits for it.
//!
//! A session's worker gives each command that it keeps a serial when the command starts, and keeps
//! for each recent one when it started, how long it ran and the status it ended with. This read
//! lets a program in another session learn that one command ended, and with what status, without
//! reading anything else of the session: no command line, no directory and no output are in an
//! answer.
//!
//! * **One binding.** A wait asks once with no serial. The worker answers with the serial of the
//!   command that runs now, or, when none runs, with the serial the next command to start will
//!   have. Every later question names that serial, and the worker answers for it alone, never for
//!   another command. The first question carries the wait's own identifier, and a repeat of it
//!   returns the first binding, so that, while the worker holds the binding (the newest 256 waits),
//!   a lost answer cannot bind the wait to a later command. A serial holds only for the worker
//!   that gave it; a replacement counts from 1 and holds no binding.
//! * **No clock orders commands.** The worker issues a serial when a command starts. It matches
//!   an end to the command that runs by the line and the start time that the shell reports, and
//!   the start time decides no order. An end that matches no start is never reported as an end.
//! * **When the worker is not sure, it says `gone`.** A serial the worker does not hold, a command
//!   that was followed by another before it ended, a command of which a report of its own line and
//!   stamp was left out by the time boundary, a session in privacy mode and a caller whose history
//!   does not reach the start of the session are all `gone`, and an answer of `gone` holds no
//!   serial and no other member.
//! * **The right comes first.** The caller needs the right to view the session and a history that
//!   reaches back to the start of the session. That is decided before any state or count of
//!   commands is given, at every question.
//! * **Local only.** Only a caller at this machine's socket may ask: a paired device, a guest and
//!   a workflow are refused by the method table, and the control daemon forwards nothing.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{CommandWaitId, SessionId};
use crate::scalars::{DurationMs, Nullable, TimestampMs, U64};

/// Parameters of `session.command.result`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionCommandResultParams {
    /// The session whose command is waited for.
    pub session_id: SessionId,
    /// The wait this question belongs to. The worker keeps what the first question bound.
    pub wait_id: CommandWaitId,
    /// The command to answer for, as an earlier answer gave it. Null on the question that binds
    /// the wait.
    pub serial: Nullable<U64>,
}

/// Where the command a wait is bound to stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommandResultState {
    /// The command is running. The answer holds its serial.
    Running,
    /// The command ended. The answer holds every member.
    Ended,
    /// No command has started since the wait was bound. The answer holds the serial of the one
    /// that will.
    NoneYet,
    /// The answer is not available: the worker does not hold the command, the command was
    /// followed by another before it ended, a report of its own line was left out by the time
    /// boundary, privacy mode is on, or the caller's history does not reach the start of the
    /// session. A serial holds only for the worker that gave it; a replacement counts from 1 and
    /// holds no binding. The answer holds nothing else.
    Gone,
    /// The worker could not take the session in time. Ask again; the answer holds nothing else.
    Busy,
    /// The session is closing or has closed, so no command of it will end the way a wait wants.
    /// The worker says so for as long as it answers. The answer holds nothing else.
    Closed,
    /// The session has no shell integration, or its handshake failed, so no command is reported.
    /// The answer holds nothing else.
    NoIntegration,
}

/// The result of `session.command.result`.
///
/// Every member is always present. A member is null unless the state says it is held: `running` and
/// `none_yet` hold the serial, `ended` holds every member, and every other state holds none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionCommandResultResult {
    /// Where the command stands.
    pub state: CommandResultState,
    /// The command's serial, which is the worker's own count of the commands it has numbered.
    pub serial: Nullable<U64>,
    /// The status the command ended with.
    pub exit_status: Nullable<U64>,
    /// How long the command ran.
    pub duration_ms: Nullable<DurationMs>,
    /// When the command started, by the shell's clock. It is shown and never used to order
    /// commands.
    pub started_at_ms: Nullable<TimestampMs>,
    /// When the command ended: the start plus the duration, added by the worker, which answers
    /// `gone` when the sum does not fit.
    pub ended_at_ms: Nullable<TimestampMs>,
}

impl SessionCommandResultResult {
    /// An answer that holds a state and nothing else.
    #[must_use]
    pub const fn only(state: CommandResultState) -> Self {
        Self {
            state,
            serial: Nullable::null(),
            exit_status: Nullable::null(),
            duration_ms: Nullable::null(),
            started_at_ms: Nullable::null(),
            ended_at_ms: Nullable::null(),
        }
    }

    /// An answer that holds a state and the serial it is about.
    #[must_use]
    pub const fn of(state: CommandResultState, serial: u64) -> Self {
        Self {
            state,
            serial: Nullable::some(U64::new(serial)),
            exit_status: Nullable::null(),
            duration_ms: Nullable::null(),
            started_at_ms: Nullable::null(),
            ended_at_ms: Nullable::null(),
        }
    }
}
