//! The calls that touch the machine. Each module owns one family of them and allows the unsafe
//! code those calls need.
//!
//! | Module | What it owns |
//! | --- | --- |
//! | `ffi` | Wide strings, owned handles, errors and identifiers |
//! | `boot` | The identifier of the current start of Windows, in a volatile registry key |
//! | `acl` | Permissions on files and directories |
//! | `registry` | Values in the machine's registry |
//! | `account` | The two boundary accounts, their rights and their sign-in |
//! | `service` | The service manager: the broker's service and the Application Identity service |
//! | `token` | The logon token Git runs under |
//! | `job` | The job every child of an invocation is made in |
//! | `launch` | Starting a program: the broker's one process creation |
//! | `sd` | The security descriptors the broker makes |
//! | `verify` | The check that the payload was signed by the publisher |
//! | `applocker` | PowerShell's application-control cmdlets and the event log |
//! | `privilege` | The backup and restore privileges, held by one thread for one privileged action |
//! | `root` | An invocation's private root: its creation and its removal |
//! | `journal` | The journal's file: each row written through before the first step that it protects, a group of rows sharing one flush, and read back after a crash |
//! | `channel` | An invocation's data pipes: the two named pipes that carry Git's output to the client |
//! | `client` | The client of an invocation: its process and token, known from the pipe and never from a message |
//! | `admission` | The admission of a held tree: the rights each object gives a sibling, the person and the broker |
//! | `rights` | What a token may do to an object, computed from the object's descriptor: the person's, the broker's own and a sibling's |
//! | `session` | The system's logon sessions: the session of a token, the list, and the wait until one is gone |
//! | `scan` | The detector scan of an invocation's end: every process, looked at once |
//! | `lifecycle` | One invocation's life: the phases, the one ending function, and recovery's process half |
//! | `walk` | The anchored walk: objects reached by identifier from a held directory |
//! | `grant` | The grant of a held tree to one invocation: an entry for its group on every object |
//! | `pipe` | The broker's local pipe |
//! | `proof` | The proof that the boundary is in force, and that it was released |
//! | `broker` | The broker service |
//! | `install` | The installation, its repair and its removal |
//! | `setup` | The setup program's command line |
//! | `stop` | The broker's stop event, and every wait that includes it |

pub mod account;
pub mod acl;
pub mod admission;
pub mod applocker;
pub mod boot;
pub mod broker;
pub mod channel;
pub mod client;
pub mod ffi;
pub mod fresh;
pub mod grant;
pub mod hold;
pub mod install;
pub mod job;
pub mod journal;
pub mod launch;
pub mod lifecycle;
pub mod listing;
pub mod pipe;
pub mod privilege;
pub mod proof;
pub mod registry;
pub mod rights;
pub mod root;
pub mod scan;
pub mod sd;
pub mod service;
pub mod session;
pub mod setup;
mod stop;
pub mod token;
pub mod verify;
pub mod walk;
