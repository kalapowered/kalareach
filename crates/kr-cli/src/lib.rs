//! The KalaReach command line.
//!
//! `kr` is a local client. It reaches the control daemon for the things the daemon owns —
//! creating a session, listing them, diagnostics — and it reaches a worker **directly** for the
//! things a session owns. That second path is deliberate: attaching reads a published descriptor
//! and challenges the worker itself, so it keeps working while the control daemon is restarting.
//!
//! | Module | What it owns |
//! | --- | --- |
//! | [`answer`] | The host's answers printed whole with `--json`, leaf by leaf |
//! | [`cli`] | The command surface: the commands, their short forms and the standard options |
//! | [`account`] | `kr account`: signing this host in to the managed account service, and where that stands |
//! | [`action`] | `kr action`: the receipt the host keeps for one action |
//! | [`bind`] | Which session, if any, this process is inside, as the sessions' workers answer |
//! | [`close_idle`] | `kr close --idle`: which sessions of one environment it closes |
//! | [`or_shell`] | What a window does where `kr new --or-shell` can make no session: the line it says and the shell it ends in |
//! | [`trial`] | The trial session of the person's shell, made and closed before a terminal profile is made a program's default |
//! | [`pair`] | `kr pair`: invitations, approving the device that answers one, and the first owner |
//! | [`daemon`] | Reaching an environment's control daemon for the commands below |
//! | [`helper`] | A session whose worker runs another release: handing the command to that release's `kr`, or saying it was not read |
//! | [`project`] | `kr project`: an environment's source repositories |
//! | [`workspace`] | `kr workspace`: the shared and isolated working copies of a repository |
//! | [`changeset`] | `kr changeset`: exact versions of a workspace's work |
//! | [`diff`] | `kr diff`: reading changes, and applying or reverting one at a named destination |
//! | [`device`] | `kr device`: the paired devices, and revoking one |
//! | [`destination`] | `kr destination`: the places notifications go besides paired devices |
//! | [`voice_credential`] | `kr voice credential`: the key this host keeps for voice calls on the owner's own account |
//! | [`secret_input`] | Reading a secret from a terminal that shows nothing, or from a pipe |
//! | [`machine`] | `kr host machine`: the machine group an environment records, and the steps that change it |
//! | [`plugin`] | `kr plugin`: plugin packages and the repositories they come from |
//! | [`resolve`] | Finding a session by number or identifier, and reaching its worker |
//! | [`startup`] | `kr host startup`, and `kr new` starting the control daemon when none is running |
//! | [`service_manager`] | The per-user service definition the service start has the user's service manager start the daemon from |
//! | [`contact`] | The contact tools an agent reaches its person through, over the Model Context Protocol |
//! | [`create`] | The palette a new session starts with |
//! | [`question`] | Reading and answering an agent's questions from the terminal |
//! | [`skill`] | Installing the contact skill and its tool configuration for an agent |
//! | [`bridge`] | `kr bridge`: the process-bridge helper and this host's enrolled environments |
//! | [`backup`] | `kr backup`: restoring a backup of this host's data with the recovery kit |
//! | [`export`] | `kr export`: a closed session's retained output, written to a file the person names |
//! | [`attach`] | Attaching a terminal, forwarding bytes, and the restoration guard |
//! | [`session`] | Driving one attachment's input, output and connection in a single loop |
//! | [`render`] | Drawing a projected session into this terminal, at canonical cell positions |
//! | [`mouse`] | A Windows console's mouse, spelled as the reports the application asked for |
//! | [`terminal`] | Raw mode, terminal size and the saved state the guard holds |
//! | [`platform`] | The one place this crate calls the operating system directly |
//! | [`setup`] | `kr setup`: the guided first run of a host, one step at a time |
//! | [`shell`] | `kr shell`: the guarded startup entries and what the integration resolved to |
//! | [`unknown`] | A mutation whose outcome the host did not establish: the command names the action and sends it no more |
//! | [`update`] | `kr host install`, `kr host update` and `kr host versions`: the releases this host keeps side by side |
//! | [`update_notice`] | The one line that says a newer host release is out |
//! | [`agent_hook`] | `kr agent hook`: the call an agent makes into a session |
//! | [`barrier`] | The lock a command takes before it writes a stored record, which an update holds across its check of the stores and its switch |
//! | [`output`] | Everything written on standard output, and the only writer there |
//! | [`report`] | Text for people and the `--json` shapes |
//! | [`workflow`] | `kr workflow`: giving a causal chain whose budget ran out a new one |
//! | [`error`] | The failures above, each with its own exit code |

pub mod account;
pub mod action;
pub mod agent_hook;
pub mod answer;
pub mod attach;
pub mod backup;
pub mod barrier;
pub mod bind;
pub mod bridge;
pub mod changeset;
pub mod child_output;
pub mod cli;
pub mod close_idle;
pub mod contact;
pub mod create;
pub mod daemon;
pub mod descriptions;
pub mod desktop_checks;
pub mod destination;
pub mod device;
pub mod diff;
pub mod doctor;
pub mod error;
pub mod export;
pub mod external;
pub mod helper;
pub mod hold;
pub mod host_restart;
pub mod host_stop;
pub mod import;
pub mod launch;
pub mod linger;
pub mod login_item;
pub mod machine;
pub mod mouse;
pub mod network;
pub mod open_link;
pub mod or_shell;
pub mod organisation;
pub mod output;
pub mod pair;
pub mod platform;
pub mod plugin;
pub mod privacy;
pub mod project;
pub mod question;
pub mod render;
pub mod repair;
pub mod report;
pub mod resolve;
pub mod restart_launch;
pub mod search_path;
pub mod secret_input;
pub mod service_manager;
pub mod session;
pub mod setup;
pub mod share;
pub mod shell;
pub mod shown;
pub mod skill;
pub mod startup;
pub mod terminal;
pub mod terminal_profile;
pub mod trial;
pub mod unknown;
pub mod update;
pub mod update_notice;
pub mod voice_credential;
pub mod wait;
pub mod windows;
pub mod workflow;
pub mod workspace;
#[cfg(unix)]
pub mod writers;

pub use crate::error::{CliError, Result};

/// The release this build reports.
pub const RELEASE: &str = env!("CARGO_PKG_VERSION");

/// Returns the build identifier of the control daemon of the release this program belongs to, where
/// that is a release of a store: the name a daemon of it reports in `host.info`. Outside a store
/// every build of one version carries the same name, so no daemon is told from another by it.
#[must_use]
pub fn controller_build_of_this_release() -> Option<String> {
    kr_ipc::install::this_process().ok().and_then(|running| {
        running
            .release()
            .map(|release| format!("kr-controller/{release}"))
    })
}

/// Returns the build identifier this client presents: `kr/` and its release, which is the name of
/// the installed release it runs from where it is one (`kr/0.2.0+4254aa6e62e5`).
///
/// # Panics
///
/// Panics when the release string is not a well-formed identifier, which would be a build fault
/// rather than a runtime condition.
#[must_use]
pub fn build_id() -> kr_protocol::ids::BuildId {
    let release =
        kr_ipc::install::this_process().map_or(RELEASE, |running| running.stated_release(RELEASE));
    // What the identifier's check refused is not rendered: the panic says which build fault this
    // is and nothing it read.
    match kr_protocol::ids::BuildId::new(format!("kr/{release}")) {
        Ok(build_id) => build_id,
        Err(_) => panic!("the build identifier is not well formed"),
    }
}
