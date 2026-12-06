//! The client for an agent that speaks the Agent Client Protocol, version 1.
//!
//! One client, in the worker, speaks to either qualified agent over its standard input and output.
//! It is closed code: what it advertises, the deadlines of the handshake, the exact session check,
//! the frame limits and the refusal of every method it did not offer are constants of this module,
//! and a connector's table pins only the facts about one agent that differ (see
//! [`kr_plugin_sdk::acp::AcpMember`]).
//!
//! | Module | What it owns |
//! | --- | --- |
//! | `frame` | A line of the agent's output at a time, and what is kept of one over the bound |
//! | `oversize` | What a line over the bound is, read from its first bytes |
//! | `text` | The rule that refuses a prompt an agent would run as a command of its own |
//! | `approval` | What a person's answer to an approval request becomes on the wire |
//! | `core` | The state machine: the handshake, the session, prompts, cancel and the refusals |
//! | `link` | The core joined to the agent's pipes |

pub mod approval;
pub mod core;
pub mod frame;
pub mod link;
pub(crate) mod ops;
pub mod oversize;
#[cfg(unix)]
pub(crate) mod receipt;
pub mod text;
