//! The answer to `shell.launch.surface`: whether a launch could be made at the root editor now.
//!
//! The answer is advice. `verified` rests on the one proof the root-editor contract gives that the
//! buffer was empty at an instant the worker can place, the reader's fence acknowledgement, and on
//! nothing the worker admitted or learned since. A launch quotes the prompt generation and the
//! buffer revision this answer names, and the worker and the reader refuse a quote that has gone
//! stale before anything is typed.
//!
//! The reasons are tested in the order [`LaunchUnverified`] declares them, and the first that
//! holds is the answer. A caller whose grant does not reach the live screen is told none of what
//! the editor is doing, nor who holds the input: both are what that screen shows.
//!
//! The answer is built in two steps, so that the input domain and a connection's list of
//! attachments are never held together. `take_seen` reads all that the domain gives in one hold
//! and lets it go. `Seen::with_owner` then asks the one thing the domain does not know, whether
//! the holder of the input is one of the asking connection's attachments.

use kr_protocol::ids::{AttachmentId, SessionId};
use kr_protocol::root::{
    LaunchEditor, LaunchInput, LaunchOffer, LaunchShell, LaunchSurfaceChanged, LaunchUnverified,
    ShellLaunchSurfaceResult,
};
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{SessionRoot, SessionState, ShellMode};
use kr_shell_integration::contract::fence::LaunchStanding;
use kr_shell_integration::contract::qualification::{
    ShellKind, integration_refuses_a_shadowed_command,
};

use crate::input_domain::{InputDomain, InputShared};
use crate::session::Session;

/// What a launch surface needs of a session and what cannot change once the session runs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LaunchFacts {
    session_id: SessionId,
    root: Option<SessionRoot>,
    shell_mode: ShellMode,
    fenced_launch: bool,
}

impl LaunchFacts {
    /// Reads the facts of `session`.
    pub(crate) fn of(session: &Session) -> Self {
        let summary = session.summary();
        Self {
            session_id: summary.session_id,
            root: summary.root,
            shell_mode: summary.shell_mode,
            fenced_launch: session.config().launch_profile.fenced_launch,
        }
    }

    /// Returns the event that tells a stream of this session what `view` says.
    pub(crate) fn surface_changed(&self, view: LaunchView) -> LaunchSurfaceChanged {
        LaunchSurfaceChanged {
            session_id: self.session_id,
            editor: view.editor,
            input: view.input,
        }
    }
}

/// What the input domain gave in one hold: the editor's standing and who holds the input.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    editor: LaunchEditor,
    holder: Option<AttachmentId>,
    shown: bool,
}

/// What a launch surface says of the editor and of the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LaunchView {
    pub(crate) editor: LaunchEditor,
    pub(crate) input: LaunchInput,
}

impl Seen {
    /// Says who holds the input, from the asking connection's side.
    ///
    /// `owns` says whether an attachment belongs to the asking connection. It is called at most
    /// once, and only when someone holds the input and the caller is shown the live screen.
    pub(crate) fn with_owner(self, owns: impl FnOnce(AttachmentId) -> bool) -> LaunchView {
        let input = if !self.shown {
            LaunchInput::Withheld
        } else if let Some(holder) = self.holder {
            if owns(holder) {
                LaunchInput::HeldHere
            } else {
                LaunchInput::HeldElsewhere
            }
        } else {
            LaunchInput::Free
        };
        LaunchView {
            editor: self.editor,
            input,
        }
    }
}

/// Reads what the launch surface needs of the domain, in one hold of it, and returns it with the
/// number of times a hold has changed what this reads.
///
/// The domain is let go before this returns, so no caller holds it while it asks for anything else.
pub(crate) fn take_seen(input: &InputShared, facts: &LaunchFacts, shown: bool) -> (Seen, u64) {
    let domain = input.lock_for_view();
    let seen = view(facts, &domain, shown);
    (seen, domain.view_epoch())
}

/// Reads what the launch surface needs of `domain`.
fn view(facts: &LaunchFacts, domain: &InputDomain, shown: bool) -> Seen {
    let standing = domain.launch_standing();
    let editor = match verdict(facts, domain.state(), standing, shown) {
        Ok((prompt_generation, buffer_revision, cwd_revision)) => LaunchEditor::Verified {
            prompt_generation,
            buffer_revision,
            cwd_revision,
        },
        Err(reason) => LaunchEditor::Unverified { reason },
    };
    Seen {
        editor,
        holder: domain.holder(),
        shown,
    }
}

/// Builds the answer for one caller.
///
/// `shown` says whether the caller's grant reaches the live screen. `owns` says whether an
/// attachment belongs to the asking connection, which is what makes the input lease `held_here`.
/// `offers` are what the host has an admitted agent package for.
pub(crate) fn answer(
    session: &Session,
    shown: bool,
    offers: Vec<LaunchOffer>,
    owns: impl FnOnce(AttachmentId) -> bool,
) -> ShellLaunchSurfaceResult {
    let facts = LaunchFacts::of(session);
    let (seen, _) = take_seen(&session.input(), &facts, shown);
    let shell = if facts.root.is_some() {
        None
    } else {
        session
            .fence()
            .and_then(|driver| driver.phase().shell())
            .map(shell_of_kind)
            .or_else(|| shell_of_program(&session.config().shell.program))
    };
    let LaunchView { editor, input } = seen.with_owner(owns);
    // The bridge states the check by the integration version it declared at its handshake, and the
    // session keeps that registration; a session with no managed bridge states nothing.
    let refuses_shadowed_command = session.root_integration().is_some_and(|registered| {
        integration_refuses_a_shadowed_command(&registered.shell.integration_version)
    });
    ShellLaunchSurfaceResult {
        session_id: facts.session_id,
        editor,
        input,
        shell: Nullable(shell),
        offers,
        refuses_shadowed_command,
    }
}

/// Returns the numbers a launch quotes when the editor is verified, and otherwise the first reason
/// it is not.
fn verdict(
    facts: &LaunchFacts,
    state: SessionState,
    standing: Option<LaunchStanding>,
    shown: bool,
) -> Result<
    (
        kr_protocol::root::PromptGeneration,
        kr_protocol::root::EditorBufferRevision,
        kr_protocol::root::CwdRevision,
    ),
    LaunchUnverified,
> {
    if matches!(state, SessionState::Closing | SessionState::Closed)
        || standing == Some(LaunchStanding::Closing)
    {
        return Err(LaunchUnverified::Closing);
    }
    if facts.root.is_some() {
        return Err(LaunchUnverified::NotAShell);
    }
    if facts.shell_mode == ShellMode::NativeCompat {
        return Err(LaunchUnverified::StockShell);
    }
    if !facts.fenced_launch {
        return Err(LaunchUnverified::ProfileForbids);
    }
    if !shown {
        return Err(LaunchUnverified::NotShown);
    }
    // A managed session always holds a driver; one that does not has no integration to launch
    // through.
    let Some(standing) = standing else {
        return Err(LaunchUnverified::IntegrationLost);
    };
    match standing {
        LaunchStanding::Closing => Err(LaunchUnverified::Closing),
        LaunchStanding::Starting => Err(LaunchUnverified::Starting),
        LaunchStanding::IntegrationLost => Err(LaunchUnverified::IntegrationLost),
        LaunchStanding::NotAtPrompt => Err(LaunchUnverified::NotAtPrompt),
        LaunchStanding::NotPrimaryPrompt => Err(LaunchUnverified::NotPrimaryPrompt),
        LaunchStanding::LaunchInProgress => Err(LaunchUnverified::LaunchInProgress),
        LaunchStanding::NoFence => Err(LaunchUnverified::NoFence),
        LaunchStanding::Fenced(editor) => {
            if !editor.acknowledged.buffer_empty {
                Err(LaunchUnverified::BufferNotEmpty)
            } else if !editor.acknowledged.pending.is_idle() {
                Err(LaunchUnverified::ReaderPending)
            } else if editor.changed {
                Err(LaunchUnverified::ChangedSinceFence)
            } else {
                Ok((
                    editor.prompt_generation,
                    editor.buffer_revision,
                    editor.cwd_revision,
                ))
            }
        }
    }
}

/// The shell a managed package is for.
const fn shell_of_kind(kind: ShellKind) -> LaunchShell {
    match kind {
        ShellKind::Zsh => LaunchShell::Zsh,
        ShellKind::Bash => LaunchShell::Bash,
        ShellKind::Fish => LaunchShell::Fish,
        ShellKind::PowerShell => LaunchShell::Powershell,
    }
}

/// The shell a program is, by its file name: the base name, lower-cased, without `.exe`.
///
/// A shell that is none of these is not one the host knows how to quote for.
fn shell_of_program(program: &str) -> Option<LaunchShell> {
    let name = std::path::Path::new(program)
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or(program)
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match name {
        "sh" | "dash" | "ash" => Some(LaunchShell::Sh),
        "zsh" => Some(LaunchShell::Zsh),
        "bash" => Some(LaunchShell::Bash),
        "fish" => Some(LaunchShell::Fish),
        "pwsh" | "powershell" => Some(LaunchShell::Powershell),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn seen(holder: Option<AttachmentId>, shown: bool) -> Seen {
        Seen {
            editor: LaunchEditor::Unverified {
                reason: LaunchUnverified::NoFence,
            },
            holder,
            shown,
        }
    }

    /// Returns the input a view says and how many times the connection's list was asked.
    fn asked_of(seen: Seen, owned: bool) -> (LaunchInput, usize) {
        let asked = Cell::new(0);
        let view = seen.with_owner(|_| {
            asked.set(asked.get() + 1);
            owned
        });
        (view.input, asked.get())
    }

    /// Nobody holds the input, so the input is free and the list is not asked.
    #[test]
    fn an_input_nobody_holds_is_free_and_the_list_is_not_asked() {
        let (input, asked) = asked_of(seen(None, true), true);
        assert_eq!(input, LaunchInput::Free);
        assert_eq!(
            asked, 0,
            "the list was asked about a holder that is not there"
        );
    }

    /// The holder is held here when the asking connection owns it and elsewhere when it does not,
    /// and the list is asked once.
    #[test]
    fn a_holder_the_connection_owns_is_held_here_and_any_other_is_held_elsewhere() {
        let holder = Some(AttachmentId::new(kr_ipc::new_uuid()));
        let (input, asked) = asked_of(seen(holder, true), true);
        assert_eq!(input, LaunchInput::HeldHere);
        assert_eq!(asked, 1, "the list was not asked once");
        let (input, asked) = asked_of(seen(holder, true), false);
        assert_eq!(input, LaunchInput::HeldElsewhere);
        assert_eq!(asked, 1);
    }

    /// A caller that is not shown the live screen is told nothing of the input, and the list is
    /// not asked on its account.
    #[test]
    fn a_caller_not_shown_the_live_screen_is_told_nothing_of_the_input() {
        let holder = Some(AttachmentId::new(kr_ipc::new_uuid()));
        let (input, asked) = asked_of(seen(holder, false), true);
        assert_eq!(input, LaunchInput::Withheld);
        assert_eq!(
            asked, 0,
            "the list was asked on behalf of a caller that is not shown"
        );
    }
}
