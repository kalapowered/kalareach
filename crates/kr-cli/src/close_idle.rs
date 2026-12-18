//! `kr close --idle`: which sessions of one environment it closes.
//!
//! A closed window and a Ctrl-D at an empty prompt each leave a live session, so a host whose every
//! new window is a session reaches its limit. This command closes the sessions that nobody can miss:
//! no attachment, a shell at a prompt, nothing running under it, and old enough that the host has
//! looked at its foreground more than twice. The judgement is a function of what the host reports of
//! one session and of one reading of its root shell's children, so its cases are a table.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kr_protocol::session::{ApplicationState, SessionState, SessionSummary};

/// The youngest a session may be and be closed. The worker has looked at the foreground of a
/// session twice by then, and a session between its create and its attach is left alone.
pub const MINIMUM_AGE: Duration = Duration::from_secs(60);

/// The one bound of the whole command: every close is asked together and none is waited for past it.
pub const BOUND: Duration = Duration::from_secs(60);

/// What the command does with one session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The session is closed.
    Close,
    /// The session is left, for this reason.
    Leave(Why),
}

/// Why a session is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The session is not live: it is being made, is closing, or has closed.
    NotLive,
    /// Someone is attached to it.
    Attached,
    /// Its root is a command a workflow started, not a shell a person left.
    ACommand,
    /// Its foreground is an agent at work, an application, an approval wait, or is not read: the host
    /// reports no state for a session of a worker that does not read its foreground.
    NotAtAPrompt,
    /// It is younger than [`MINIMUM_AGE`].
    TooYoung,
    /// The shell at the prompt has a job running under it, which the close would end.
    JobsRunning,
    /// The shell's children could not be read, so it is not known to be alone.
    JobsUnread,
}

/// What the command does with `summary`, `now_ms` milliseconds after the epoch, where
/// `shell_is_alone` is [`shell_is_alone`]'s reading of it.
#[must_use]
pub fn judge(summary: &SessionSummary, now_ms: u64, shell_is_alone: Option<bool>) -> Verdict {
    if summary.state != SessionState::Live {
        return Verdict::Leave(Why::NotLive);
    }
    if summary.attachment_count.get() != 0 {
        return Verdict::Leave(Why::Attached);
    }
    if summary.root.is_some() {
        return Verdict::Leave(Why::ACommand);
    }
    if summary.application_state.0 != Some(ApplicationState::ShellReady)
        || summary.application.is_some()
    {
        return Verdict::Leave(Why::NotAtAPrompt);
    }
    let youngest_allowed = summary
        .created_at_ms
        .get()
        .saturating_add(MINIMUM_AGE.as_secs() * 1000);
    if youngest_allowed > now_ms {
        return Verdict::Leave(Why::TooYoung);
    }
    match shell_is_alone {
        Some(true) => Verdict::Close,
        Some(false) => Verdict::Leave(Why::JobsRunning),
        None => Verdict::Leave(Why::JobsUnread),
    }
}

/// Whether the session's root shell has nothing running under it, from the kernel's list of its
/// children. A shell at its prompt that runs a job in the background reads `shell_ready` all the
/// same, and the close would end that job; where the list cannot be read the answer is `None`.
#[must_use]
pub fn shell_is_alone(summary: &SessionSummary) -> Option<bool> {
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    {
        let identity = summary.root_process.0.as_ref()?;
        let pid = u32::try_from(identity.pid.get()).ok()?;
        kr_ipc::identity::children_of(pid)
            .ok()
            .map(|children| children.is_empty())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    {
        let _ = summary;
        None
    }
}

/// The time now, in milliseconds after the epoch, as the host stamps a session's creation.
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    use kr_protocol::ids::{EnvironmentId, SessionEpoch, SessionId};
    use kr_protocol::scalars::{Nullable, TimestampMs, U64, Uuid};
    use kr_protocol::session::{Dimensions, DisplayNumber, SessionRoot, ShellMode};

    /// When the host reports the session the cases judge: a minute and a second after its creation.
    const NOW: u64 = 1_000 + 61_000;

    /// A live session at its prompt with no attachment, created at millisecond 1000, that the command
    /// closes at [`NOW`] where its shell is alone.
    fn idle() -> SessionSummary {
        SessionSummary {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            session_epoch: SessionEpoch::V1,
            environment_id: EnvironmentId::new(Uuid::from_bytes([9; 16])),
            display_number: DisplayNumber::new(1),
            state: SessionState::Live,
            shell_mode: ShellMode::NativeCompat,
            shell_path: "/bin/sh".to_owned(),
            cwd: "/work".to_owned(),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            desktop: kr_protocol::identity::DesktopBinding::none(),
            created_at_ms: TimestampMs::new(1_000),
            dimensions: Dimensions::new(80, 24),
            attachment_count: U64::ZERO,
            application_state: Nullable::some(ApplicationState::ShellReady),
            root_process: Nullable::null(),
            closure: Nullable::null(),
            environment_sources: None,
            root: None,
            application: None,
        }
    }

    #[test]
    fn a_live_unattached_session_at_its_prompt_with_its_shell_alone_is_closed() {
        assert_eq!(judge(&idle(), NOW, Some(true)), Verdict::Close);
    }

    #[test]
    fn a_session_that_is_not_live_is_left() {
        for state in [
            SessionState::Creating,
            SessionState::Closing,
            SessionState::Closed,
        ] {
            let mut session = idle();
            session.state = state;
            assert_eq!(
                judge(&session, NOW, Some(true)),
                Verdict::Leave(Why::NotLive),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_session_with_an_attachment_is_left_however_many() {
        for count in [1, 2, 32] {
            let mut session = idle();
            session.attachment_count = U64::new(count);
            assert_eq!(
                judge(&session, NOW, Some(true)),
                Verdict::Leave(Why::Attached),
                "{count} attachments"
            );
        }
    }

    #[test]
    fn a_session_whose_foreground_is_busy_waiting_or_not_read_is_left() {
        for state in [
            Nullable::some(ApplicationState::AgentBusy),
            Nullable::some(ApplicationState::AwaitingInput),
            Nullable::some(ApplicationState::AwaitingApproval),
            Nullable::null(),
        ] {
            let mut session = idle();
            session.application_state = state;
            assert_eq!(
                judge(&session, NOW, Some(true)),
                Verdict::Leave(Why::NotAtAPrompt),
                "{:?}",
                session.application_state
            );
        }
        let mut named = idle();
        named.application = Some("vim".to_owned());
        assert_eq!(
            judge(&named, NOW, Some(true)),
            Verdict::Leave(Why::NotAtAPrompt),
            "an application the host names holds the foreground, whatever the state says"
        );
    }

    #[test]
    fn a_session_whose_root_is_a_command_is_left() {
        let mut session = idle();
        session.root = Some(SessionRoot::Command);
        assert_eq!(
            judge(&session, NOW, Some(true)),
            Verdict::Leave(Why::ACommand)
        );
    }

    #[test]
    fn a_session_younger_than_a_minute_is_left_and_one_of_exactly_a_minute_is_closed() {
        let created = idle().created_at_ms.get();
        let a_minute = MINIMUM_AGE.as_secs() * 1000;
        assert_eq!(
            judge(&idle(), created + a_minute - 1, Some(true)),
            Verdict::Leave(Why::TooYoung)
        );
        assert_eq!(
            judge(&idle(), created + a_minute, Some(true)),
            Verdict::Close
        );
        assert_eq!(
            judge(&idle(), 0, Some(true)),
            Verdict::Leave(Why::TooYoung),
            "a session made after the clock the command reads is young"
        );
    }

    #[test]
    fn a_shell_with_a_job_or_with_children_that_cannot_be_read_is_left() {
        assert_eq!(
            judge(&idle(), NOW, Some(false)),
            Verdict::Leave(Why::JobsRunning)
        );
        assert_eq!(judge(&idle(), NOW, None), Verdict::Leave(Why::JobsUnread));
    }

    #[test]
    fn the_first_reason_that_holds_is_the_one_given() {
        let mut session = idle();
        session.state = SessionState::Closing;
        session.attachment_count = U64::new(1);
        assert_eq!(
            judge(&session, 0, Some(false)),
            Verdict::Leave(Why::NotLive)
        );
    }

    #[test]
    fn a_session_with_no_root_process_reads_as_not_known_to_be_alone() {
        assert_eq!(shell_is_alone(&idle()), None);
    }
}
