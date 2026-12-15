//! What the command line can fail with, and the exit code each failure produces.
//!
//! Exit codes are part of the command's contract: a script can tell a usage mistake from a session
//! that does not exist from a host that is not running, without parsing text.

use kr_client::retry::UserAction;
use kr_client::shown;
use kr_client::shown::{Said, Shown};

/// A command-line failure.
///
/// What it says is a [`Shown`], so neither its line on stderr nor its `--json` document carries
/// what a host, a file or the person's own arguments held: [`Said`] is its `Display` and its
/// `Debug`. Two variants hold another crate's value because the command matches on what is inside
/// ([`Self::Refused`] and [`Self::Ipc`]); each is rendered through its door or reducer, and neither
/// is this error's `source()`.
#[non_exhaustive]
pub enum CliError {
    /// The arguments are not a valid request.
    Usage(Shown),
    /// The host is not running, or is not configured.
    HostUnavailable(Shown),
    /// The named session does not exist.
    UnknownSession(Shown),
    /// A display number names sessions in more than one environment.
    AmbiguousSession(Shown),
    /// The command must run inside a session and did not.
    NotInSession,
    /// The host does not implement the requested shell integration mode.
    ShellIntegrationUnsupported(Shown),
    /// The command needs a terminal and does not have one.
    NotATerminal,
    /// No terminal application could be opened.
    TerminalUnavailable(Shown),
    /// The terminal could not be read or changed.
    Terminal(Shown),
    /// The outer terminal did not complete the bounded capability handshake.
    TerminalProbeFailed(Shown),
    /// The host refused the request.
    ///
    /// A person is told what the host said and the direct action its code calls for, and not the
    /// code: section 23 has the interface translate codes into actions and keep protocol internals
    /// out of what it shows. The code is in [`CliError::code`] and in a `--json` failure.
    Refused(kr_protocol::error::ProtocolError),
    /// A refusal that says itself what a person does about it, and the action it names is the one
    /// said, not the one the code calls for.
    ///
    /// A managed service knows more about its refusal than the code carries. A refusal this command
    /// makes in words that already say what to do is also said this way, with no action after it:
    /// [`CliError::refused_in_its_own_words`]. So is the host's refusal of a command that runs Git
    /// as a host that is not set up for it, whose sentence says what to do.
    ServiceRefused {
        /// What the service said was wrong.
        error: kr_protocol::error::ProtocolError,
        /// What a person does about it.
        action: kr_client::retry::UserAction,
    },
    /// The host refused to show the receipt of the earlier action that a later request names, and
    /// the command says what holds if the host holds no receipt for it.
    ///
    /// A person is told the host's words and then that sentence. No action is chosen by the code
    /// after them: the code says an argument cannot be used, the command did not read a cause, and
    /// the standing action for the code ("update this app or the host") names a version mismatch
    /// that the sentence contradicts in the commonest state. A `--json` failure carries the code and
    /// the host's words alone, as it did before the sentence was added.
    ReadRefused {
        /// What the host said was wrong.
        error: kr_protocol::error::ProtocolError,
        /// What holds if the host holds no receipt, and what a person does then.
        then: Shown,
    },
    /// The attached session closed, and not cleanly: its shell failed or something ended it.
    ///
    /// The attachment itself did what it was for, so this is no refusal and no lost host. It is
    /// the general failure, and the sentence carries what the closure record says.
    SessionClosed(Shown),
    /// The host acted and did not finish what was asked, such as an apply that wrote part of a
    /// change or one whose result it cannot establish, or what followed an action failed, such as
    /// reading the reply to an answer a worker took. The command's own output carries what the
    /// host reported.
    Unfinished {
        /// The stable code the failure carries.
        code: kr_protocol::error::ErrorCode,
        /// What did not finish, for a person.
        message: Shown,
    },
    /// A person's answer was not taken by its session's worker, or whether it was is not known, so
    /// it is kept on this device. `kr question drafts` shows it and `kr question send` sends it;
    /// nothing else does.
    AnswerKept {
        /// The stable code the failure carries.
        code: kr_protocol::error::ErrorCode,
        /// What happened to the answer, for a person.
        message: Shown,
    },
    /// Local IPC failed.
    Ipc(kr_ipc::IpcError),
    /// An update of this host waits: something live holds it, or another update is running. What
    /// it stopped runs again, and the sentence says what holds it and what to do.
    UpdateDeferred(Shown),
    /// A guided pairing was cancelled: the invitation was withdrawn, or the device that answered
    /// it was denied, and nothing was paired.
    PairingCancelled(Shown),
    /// A guided pairing's invitation ended without a pairing and the person did not ask for a new
    /// one.
    PairingNotRenewed(Shown),
    /// The security library did not start, so the command did not run. `said` is what a person is
    /// told, `detail` the library's own account of it, and `status` the exit status.
    LibraryUnavailable {
        /// What happened and what a person can do.
        said: Shown,
        /// The library's own account, which a log and the line under the sentence carry.
        detail: Shown,
        /// The exit status.
        status: u8,
    },
    /// A wait for the end of a command of another session ended with no status to give. The
    /// command has written its own result, which says why.
    NoEnd(crate::wait::NoEnd),
    /// Something else failed.
    Other(Shown),
}

impl Said for CliError {
    fn said(&self) -> Shown {
        match self {
            Self::Usage(said)
            | Self::HostUnavailable(said)
            | Self::ShellIntegrationUnsupported(said)
            | Self::TerminalUnavailable(said)
            | Self::Terminal(said)
            | Self::TerminalProbeFailed(said)
            | Self::SessionClosed(said)
            | Self::UpdateDeferred(said)
            | Self::PairingCancelled(said)
            | Self::PairingNotRenewed(said)
            | Self::LibraryUnavailable { said, .. }
            | Self::Other(said)
            | Self::Unfinished { message: said, .. }
            | Self::AnswerKept { message: said, .. } => said.clone(),
            Self::NoEnd(why) => Shown::said(why.line()),
            Self::UnknownSession(selector) => shown!("no session {}", selector.clone()),
            Self::AmbiguousSession(selector) => shown!(
                "{} names a session in more than one environment; give the session identifier",
                selector.clone()
            ),
            Self::NotInSession => {
                Shown::said("this command needs a session; run it inside one or name the session")
            }
            #[cfg(unix)]
            Self::NotATerminal => Shown::said("this command needs a terminal"),
            #[cfg(windows)]
            Self::NotATerminal => Shown::said(
                "this command needs a Windows console: run it in a console window or in Windows \
                 Terminal",
            ),
            Self::Refused(error) => refusal_said(error, kr_client::retry::user_action(error.code)),
            Self::ServiceRefused { error, action } => refusal_said(error, *action),
            Self::ReadRefused { error, then } => {
                shown!("{}\n{}", Shown::protocol(error), then.clone())
            }
            Self::Ipc(error) => Shown::ipc(error),
        }
    }
}

/// What a person is told of a refusal: what the refuser said, and the direct action after it where
/// there is one. A code that calls for nothing is said by its message alone, and so is a refusal
/// that says what to do in its own words ([`CliError::ServiceRefused`] with no action).
fn refusal_said(error: &kr_protocol::error::ProtocolError, action: UserAction) -> Shown {
    match action {
        UserAction::Nothing => Shown::protocol(error),
        action => shown!(
            "{}\n{}",
            Shown::protocol(error),
            Shown::said(action.message())
        ),
    }
}

kr_client::display_as_said!(CliError);
kr_client::debug_as_display!(CliError);

/// No variant is this error's `source()`: what each says is in its own rendering, and the two
/// values another crate built are rendered through their door and reducer here, never whole.
impl std::error::Error for CliError {}

impl From<kr_ipc::IpcError> for CliError {
    fn from(error: kr_ipc::IpcError) -> Self {
        Self::Ipc(error)
    }
}

impl CliError {
    /// Builds a refusal this command made itself, in words that already say what a person does
    /// about it.
    ///
    /// A host's refusal knows nothing more than its code, so a person is also told the action the
    /// code calls for. A refusal made here is worded for the case it refuses, and adding an
    /// action chosen by its code would put a second, general instruction after the specific one.
    /// It is said by those words alone, and `--json` still carries its code.
    #[must_use]
    pub fn refused_in_its_own_words(
        code: kr_protocol::error::ErrorCode,
        message: impl Into<Shown>,
    ) -> Self {
        Self::ServiceRefused {
            error: kr_client::error::refusal(code, message.into()),
            action: UserAction::Nothing,
        }
    }

    /// Builds the failure of a command whose security library did not start.
    #[must_use]
    pub fn library_unavailable(failure: &kr_crypto::start::StartFailure) -> Self {
        Self::LibraryUnavailable {
            said: Shown::said(failure.sentence(kr_crypto::start::Ask::Command)),
            detail: Shown::library_start(failure),
            status: failure.status(),
        }
    }

    /// Returns the line a failure adds under what it says, when it has one: the library's own
    /// account of why it did not start.
    #[must_use]
    pub const fn detail(&self) -> Option<&Shown> {
        match self {
            Self::LibraryUnavailable { detail, .. } => Some(detail),
            _ => None,
        }
    }

    /// Returns what a `--json` failure carries as its `message`.
    ///
    /// What a person is told of a refusal leaves its code out, and a script reads the code as a
    /// field beside the message. The message it has always been given for a refusal begins with
    /// that code, and is kept as it was.
    #[must_use]
    pub fn machine_message(&self) -> Shown {
        match self {
            Self::Refused(error)
            | Self::ServiceRefused { error, .. }
            | Self::ReadRefused { error, .. } => {
                shown!("{}: {}", error.code, Shown::protocol(error))
            }
            other => other.said(),
        }
    }

    /// The exit code of a pairing that the person cancelled: nothing was paired.
    pub const PAIRING_CANCELLED: u8 = 10;
    /// The exit code of a pairing whose invitation ended and the person asked for no new one.
    pub const PAIRING_NOT_RENEWED: u8 = 11;
    /// The exit code of a run that could not finish and says why: after it, a device may be
    /// paired.
    pub const PAIRING_NOT_KNOWN: u8 = 1;

    /// Returns the exit code this failure produces.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::HostUnavailable(_) => 3,
            Self::UnknownSession(_) | Self::NotInSession => 4,
            Self::AmbiguousSession(_) => 5,
            Self::ShellIntegrationUnsupported(_) => 2,
            Self::NotATerminal | Self::Terminal(_) | Self::TerminalProbeFailed(_) => 6,
            Self::TerminalUnavailable(_) => 7,
            Self::Refused(_) | Self::ServiceRefused { .. } | Self::ReadRefused { .. } => 8,
            Self::UpdateDeferred(_) => 9,
            Self::NoEnd(why) => why.exit_code(),
            Self::PairingCancelled(_) => Self::PAIRING_CANCELLED,
            Self::PairingNotRenewed(_) => Self::PAIRING_NOT_RENEWED,
            Self::LibraryUnavailable { status, .. } => *status,
            Self::Ipc(_) | Self::AnswerKept { .. } => 3,
            Self::SessionClosed(_) | Self::Unfinished { .. } | Self::Other(_) => 1,
        }
    }

    /// Returns the stable code a `--json` failure carries.
    #[must_use]
    pub const fn code(&self) -> kr_protocol::error::ErrorCode {
        match self {
            Self::Usage(_) => kr_protocol::error::ErrorCode::InvalidArgument,
            Self::HostUnavailable(_) | Self::Ipc(_) => {
                kr_protocol::error::ErrorCode::HostNotConfigured
            }
            Self::UnknownSession(_) => kr_protocol::error::ErrorCode::UnknownSession,
            Self::NotInSession => kr_protocol::error::ErrorCode::NotInKrSession,
            Self::ShellIntegrationUnsupported(_) => {
                kr_protocol::error::ErrorCode::ShellIntegrationUnsupported
            }
            Self::AmbiguousSession(_) => kr_protocol::error::ErrorCode::AmbiguousSession,
            Self::NotATerminal | Self::Terminal(_) | Self::TerminalProbeFailed(_) => {
                kr_protocol::error::ErrorCode::TerminalProbeFailed
            }
            Self::TerminalUnavailable(_) => kr_protocol::error::ErrorCode::TerminalUnavailable,
            Self::Refused(error)
            | Self::ServiceRefused { error, .. }
            | Self::ReadRefused { error, .. } => error.code,
            Self::SessionClosed(_) | Self::NoEnd(crate::wait::NoEnd::Closed) => {
                kr_protocol::error::ErrorCode::SessionClosed
            }
            Self::NoEnd(crate::wait::NoEnd::NoShellIntegration) => {
                kr_protocol::error::ErrorCode::ShellIntegrationUnsupported
            }
            Self::NoEnd(_) => kr_protocol::error::ErrorCode::ResourceUnavailable,
            Self::PairingCancelled(_) => kr_protocol::error::ErrorCode::PairingRejected,
            Self::PairingNotRenewed(_) => kr_protocol::error::ErrorCode::PairingExpired,
            Self::Unfinished { code, .. } | Self::AnswerKept { code, .. } => *code,
            Self::LibraryUnavailable { .. } => kr_protocol::error::ErrorCode::LibraryUnavailable,
            Self::UpdateDeferred(_) | Self::Other(_) => {
                kr_protocol::error::ErrorCode::ResourceUnavailable
            }
        }
    }
}

impl From<kr_protocol::error::ProtocolError> for CliError {
    fn from(error: kr_protocol::error::ProtocolError) -> Self {
        Self::Refused(error)
    }
}

/// The result of a command.
pub type Result<T> = std::result::Result<T, CliError>;

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-07.50: every failure exits with a status other than zero, and each kind of failure
    /// with its own.
    #[test]
    fn each_failure_has_its_own_exit_code() {
        let codes = [
            CliError::Usage(Shown::said("")).exit_code(),
            CliError::HostUnavailable(Shown::said("")).exit_code(),
            CliError::UnknownSession(Shown::said("")).exit_code(),
            CliError::AmbiguousSession(Shown::said("")).exit_code(),
            CliError::NotATerminal.exit_code(),
            CliError::TerminalUnavailable(Shown::said("")).exit_code(),
            CliError::UpdateDeferred(Shown::said("")).exit_code(),
            CliError::PairingCancelled(Shown::said("")).exit_code(),
            CliError::PairingNotRenewed(Shown::said("")).exit_code(),
            CliError::library_unavailable(
                &kr_crypto::start::decide(Err(kr_crypto::CryptoError::LibraryUnavailable {
                    code: -1,
                }))
                .expect_err("a failed start stops the command"),
            )
            .exit_code(),
        ];
        let mut sorted = codes;
        sorted.sort_unstable();
        let unique = {
            let mut unique = sorted;
            let mut seen = unique.to_vec();
            seen.dedup();
            unique.sort_unstable();
            seen.len()
        };
        assert_eq!(unique, codes.len(), "the codes are distinguishable");
        assert!(
            codes.iter().all(|code| *code != 0),
            "a failure never exits zero"
        );
    }
}
