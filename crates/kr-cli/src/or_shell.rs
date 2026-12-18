//! What a window does where `kr new --attach --or-shell` can make no session: the line it says and
//! the shell it ends in.
//!
//! A terminal profile's command is all its window runs, so a command that fails leaves nothing to
//! type into. With `--or-shell` every ending before the session exists is the person's own shell,
//! after one line that says why it is not a session, and a window that works says nothing. This
//! module holds the parts that decide: the words, the order in which a shell is chosen, the first
//! step of a window from what its process stands in, and the replacement of the process by the
//! shell. The command's own flow is in `kr`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kr_client::shown;
use kr_client::shown::Shown;
use kr_protocol::error::ErrorCode;

use crate::bind::Membership;

/// The flag, as the raw command line is read for it before anything can fail.
pub const FLAG: &str = "--or-shell";

/// How long a create may go unanswered before the window says what it waits for.
pub const WAIT_BEFORE_THE_LINE: Duration = Duration::from_secs(2);

/// What the window says when the create has gone unanswered for [`WAIT_BEFORE_THE_LINE`]. A start
/// file that asks a question or starts another shell never qualifies, so the create can take
/// half a minute; Ctrl-C and the end of the window leave the wait for the plain shell.
pub const WAIT_LINE: &str = "KalaReach is starting your shell; press Ctrl-C for a plain shell";

/// The longest a host's own reason is in the line that carries it, in characters.
pub const REASON_LIMIT: usize = 80;

/// The shell that stands last in every choice.
const LAST_SHELL: &str = "/bin/sh";

/// Whether the shell is started as a login shell: on macOS it is, as a session's own is, and
/// elsewhere it is an interactive one.
pub const LOGIN: bool = cfg!(target_os = "macos");

/// Whether the command line asks for `--or-shell`, read as the operating system gave it, as `--json`
/// is read: a literal `--` ends the options, so what follows it asks for nothing, and an argument
/// that is not text is compared and never decoded.
#[must_use]
pub fn asked_for<I, A>(arguments: I) -> bool
where
    I: IntoIterator<Item = A>,
    A: AsRef<OsStr>,
{
    arguments
        .into_iter()
        .skip(1)
        .take_while(|argument| argument.as_ref() != "--")
        .any(|argument| argument.as_ref() == FLAG)
}

/// Why a window has no session, as the line before its plain shell says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// No daemon answers and a start is chosen: a typed `kr` starts it.
    NotRunning,
    /// No daemon answers and no start is chosen.
    NotSetUp,
    /// No daemon answers and the configuration document cannot be used, which also chooses no start.
    SettingsUnusable,
    /// The host refused the create because the environment holds as many sessions as it may.
    NoRoom,
    /// The host refused the create, and this account's record says the shell has no startup entry.
    NoStartupEntry,
    /// The host refused the create for another reason, or an older host did not say.
    Refused(Shown),
}

impl Fallback {
    /// What a look at a host with no daemon running makes of the configuration: a start is chosen,
    /// nothing is chosen, or the document that would choose cannot be used.
    #[must_use]
    pub const fn when_nothing_answers(start_chosen: bool, document_unusable: bool) -> Self {
        if start_chosen {
            Self::NotRunning
        } else if document_unusable {
            Self::SettingsUnusable
        } else {
            Self::NotSetUp
        }
    }

    /// What the host's refusal of a create comes to. The two refusals whose remedy a line can name
    /// have a line of their own, whole; every other is its first line, cut.
    ///
    /// The host's code for a shell that cannot be managed also stands for start files that do not
    /// qualify in time, a root shell that was replaced and a shell with no package, so the line that
    /// names the startup entry is said only where `entry_missing` finds the record of this account
    /// without one. It is asked only for that code.
    #[must_use]
    pub fn of_refusal(code: ErrorCode, said: &Shown, entry_missing: impl FnOnce() -> bool) -> Self {
        match code {
            ErrorCode::SessionLimit => Self::NoRoom,
            ErrorCode::ShellIntegrationUnsupported if entry_missing() => Self::NoStartupEntry,
            _ => Self::Refused(said.clone()),
        }
    }

    /// The one line the window says before its shell.
    ///
    /// The limit has no number: it is a setting of each environment, and the line is said by a
    /// window that cannot read which one. Its remedy is the command that closes the idle sessions,
    /// because `kr close` alone says it is not in a session where a window's shell is none.
    #[must_use]
    pub fn line(&self) -> Shown {
        match self {
            Self::NotRunning => {
                Shown::said("plain shell: KalaReach is not running; type kr to start it")
            }
            Self::NotSetUp => Shown::said("plain shell: KalaReach is not set up; run kr setup"),
            Self::SettingsUnusable => {
                Shown::said("plain shell: KalaReach cannot read its settings; run kr doctor")
            }
            Self::NoRoom => Shown::said(
                "plain shell: KalaReach has no room for another session; kr close --idle frees \
                 room",
            ),
            Self::NoStartupEntry => Shown::said(
                "plain shell: KalaReach has no startup entry for your shell; run kr shell install",
            ),
            Self::Refused(reason) => shown!(
                "plain shell: KalaReach made no session ({})",
                reason.first_line_within(REASON_LIMIT)
            ),
        }
    }
}

/// Whether the record of this account says that its shell has no startup entry. A record that
/// cannot be read, a shell that is not one KalaReach qualifies and an account whose paths cannot
/// be found are no such word.
#[must_use]
pub fn shell_entry_missing() -> bool {
    kr_ipc::paths::HostPaths::discover().is_ok_and(|paths| {
        matches!(
            crate::terminal_profile::shell_entry(&paths),
            Some((_, kr_shell_integration::host::startup::EntryInPlace::No))
        )
    })
}

/// What a window's process stands in, as far as its first step is concerned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Here {
    /// Standard input, standard output and standard error are all terminals.
    pub at_a_terminal: bool,
    /// Another process group holds the foreground of the terminal.
    pub in_the_background: bool,
    /// The effective user is root.
    pub as_root: bool,
    /// `KR_ATTACHMENT` is set: an attachment's own process tree, which is inside a session.
    pub attachment_variable: bool,
    /// `KR_SESSION` is set: a session's own process tree, or a window that inherited it.
    pub session_variable: bool,
}

/// What a window does first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    /// Ask for a session.
    MakeASession,
    /// `KR_SESSION` is set: ask the named session's worker whether this process is inside it, and
    /// decide with [`after_the_probe`].
    ProbeTheVariable,
    /// Run the person's shell and say nothing: a window of a session, a process in the background and
    /// the root account never get a session of their own from here.
    PlainShell,
    /// Refuse, with no shell: there is no terminal for a shell to be given.
    NoTerminal,
}

/// The first step of a window.
///
/// The variable of an attachment skips at once. The variable of a session is a hint that a stale
/// environment can keep after its session has gone, so it is asked about where it is set.
#[must_use]
pub const fn first_step(here: Here) -> Step {
    if !here.at_a_terminal {
        Step::NoTerminal
    } else if here.in_the_background || here.as_root || here.attachment_variable {
        Step::PlainShell
    } else if here.session_variable {
        Step::ProbeTheVariable
    } else {
        Step::MakeASession
    }
}

/// What the answer of the probe makes of the step. Only `Outside` is an answer that the session
/// the variable names does not hold this process, so the variable is stale and the window goes on;
/// inside, and every answer that is none, leave the window alone.
#[must_use]
pub const fn after_the_probe(answer: &Membership) -> Step {
    match answer {
        Membership::Outside => Step::MakeASession,
        Membership::Inside(_) | Membership::Unknown(_) | Membership::Unreadable(_) => {
            Step::PlainShell
        }
    }
}

/// The programs a window may be given as its shell, in the order they are tried: `$SHELL` where it
/// names an executable file, the account's login shell where the user database names one that is,
/// and `/bin/sh` last. A name that is not an absolute path, and one that is named twice, is
/// left out.
#[must_use]
pub fn shells(
    from_the_environment: Option<OsString>,
    from_the_account: Option<String>,
    is_executable: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for candidate in [
        from_the_environment.map(PathBuf::from),
        from_the_account.map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        if candidate.is_absolute() && !found.contains(&candidate) && is_executable(&candidate) {
            found.push(candidate);
        }
    }
    let last = PathBuf::from(LAST_SHELL);
    if !found.contains(&last) {
        found.push(last);
    }
    found
}

/// Whether `path` is a file that its owner may run.
#[cfg(unix)]
#[must_use]
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The shells of this process, in the order they are tried.
#[cfg(unix)]
#[must_use]
pub fn shells_of_this_process() -> Vec<PathBuf> {
    shells(
        std::env::var_os("SHELL"),
        kr_ipc::paths::passwd_entry().and_then(|entry| entry.shell),
        is_executable,
    )
}

/// Replaces this process with the first of `shells` that can be run, as a login shell where `login`
/// says so, and returns only the failure of the last when none can.
///
/// The process is replaced, not left as the shell's parent: a status of `kr` would otherwise stand
/// for a shell that was never given, and terminal programs ask before they close a window whose
/// main process has a child. The standard library restores the default disposition of `SIGPIPE`
/// and an empty signal mask for a program it replaces the process with, so the shell starts as
/// any other would.
#[cfg(unix)]
#[must_use]
pub fn into_a_shell(shells: &[PathBuf], login: bool) -> std::io::Error {
    use std::os::unix::process::CommandExt as _;

    let mut last = std::io::Error::from(std::io::ErrorKind::NotFound);
    for shell in shells {
        let mut command = std::process::Command::new(shell);
        if login && let Some(name) = shell.file_name() {
            let mut dashed = OsString::from("-");
            dashed.push(name);
            command.arg0(dashed);
        }
        last = command.exec();
    }
    last
}

/// How long a window waits to reach the daemon, hear its hello and read what it creates by default.
pub const LOOK_DEADLINE: Duration = Duration::from_secs(3);

/// How long the close of a session that was made and could not be attached is given.
pub const CLOSE_BOUND: Duration = Duration::from_secs(3);

/// Whether the way to the shell is closed: the host answered the create, so what follows is the
/// command's own failure and holds the window for a key, or a shell was asked for and could not be
/// run, which a second ask would not change.
static SPENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Closes the way to the shell.
pub fn spend() {
    SPENT.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether the way to the shell is closed.
#[must_use]
pub fn is_spent() -> bool {
    SPENT.load(std::sync::atomic::Ordering::SeqCst)
}

/// Ends the command in the shell, after `fallback`'s line where there is one, and returns only the
/// failure to run any shell, which closes the way to a second try.
#[must_use]
pub fn into_the_shell(fallback: Option<&Fallback>) -> crate::error::CliError {
    if let Some(fallback) = fallback {
        crate::report::say(&fallback.line());
    }
    spend();
    #[cfg(unix)]
    {
        let error = into_a_shell(&shells_of_this_process(), LOGIN);
        crate::error::CliError::Other(shown!("no shell could be run: {}", Shown::io(&error)))
    }
    #[cfg(not(unix))]
    {
        crate::error::CliError::Other(Shown::said(
            "this system has no shell for a window to end in",
        ))
    }
}

/// Makes a panic before the create is answered end in the shell, after a line.
///
/// A terminal that this command has put in a mode of its own is put back first by the code that
/// put it there; until the create is answered this command changes none, so there is nothing
/// to put back here.
#[cfg(unix)]
pub fn arm_panic_hook() {
    std::panic::set_hook(Box::new(|_| {
        if !is_spent() {
            let _ = into_the_shell(Some(&Fallback::Refused(Shown::said(
                "kr stopped unexpectedly",
            ))));
        }
    }));
}

/// Takes the hook of [`arm_panic_hook`] off, as the host's answer to the create makes a panic
/// the command's own failure.
pub fn disarm_panic_hook() {
    let _ = std::panic::take_hook();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(fallback: &Fallback) -> String {
        fallback.line().into_string()
    }

    #[test]
    fn the_flag_is_read_from_the_raw_line_up_to_a_double_dash() {
        assert!(asked_for(["kr", "new", "--attach", "--or-shell"]));
        assert!(asked_for(["kr", "--or-shell", "new"]));
        assert!(!asked_for(["kr", "new", "--attach"]));
        assert!(!asked_for(["kr", "new", "--", "--or-shell"]));
        // The program's own name is not an argument.
        assert!(!asked_for(["--or-shell"]));
        assert!(!asked_for(["kr", "new", "--or-shells"]));
    }

    #[test]
    fn an_argument_that_is_not_text_is_compared_and_never_decoded() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;

            let odd = OsString::from_vec(vec![0xff, 0xfe]);
            assert!(!asked_for([OsString::from("kr"), odd.clone()]));
            assert!(asked_for([
                OsString::from("kr"),
                odd,
                OsString::from("--or-shell")
            ]));
        }
    }

    #[test]
    fn each_cause_has_one_line_that_starts_with_the_same_words() {
        let lines = [
            Fallback::NotRunning,
            Fallback::NotSetUp,
            Fallback::SettingsUnusable,
            Fallback::NoRoom,
            Fallback::NoStartupEntry,
            Fallback::Refused(Shown::said("a reason")),
        ]
        .map(|fallback| said(&fallback));
        for line in &lines {
            assert!(line.starts_with("plain shell: KalaReach "), "{line}");
            assert!(!line.contains('\n'), "{line}");
        }
        let distinct: std::collections::BTreeSet<_> = lines.iter().collect();
        assert_eq!(distinct.len(), lines.len(), "no two causes share a line");
    }

    #[test]
    fn a_host_that_is_down_with_a_start_chosen_says_a_typed_kr_starts_it() {
        assert_eq!(
            said(&Fallback::when_nothing_answers(true, false)),
            "plain shell: KalaReach is not running; type kr to start it"
        );
        // A start chosen outranks a document that is flagged: the start is what a typed kr reads.
        assert_eq!(
            Fallback::when_nothing_answers(true, true),
            Fallback::NotRunning
        );
    }

    #[test]
    fn nothing_chosen_has_two_lines_because_the_causes_differ() {
        assert_eq!(
            said(&Fallback::when_nothing_answers(false, false)),
            "plain shell: KalaReach is not set up; run kr setup"
        );
        assert_eq!(
            said(&Fallback::when_nothing_answers(false, true)),
            "plain shell: KalaReach cannot read its settings; run kr doctor"
        );
    }

    #[test]
    fn the_limit_line_names_the_command_that_frees_room_and_no_number() {
        let line = said(&Fallback::of_refusal(
            ErrorCode::SessionLimit,
            &Shown::said("environment already has 12 of 12"),
            || unreachable!("a limit does not ask about the startup entry"),
        ));
        assert!(line.contains("kr close --idle"), "{line}");
        assert!(
            !line.chars().any(|character| character.is_ascii_digit()),
            "{line}"
        );
    }

    #[test]
    fn a_refusal_for_the_startup_entry_keeps_its_remedy_whole_where_the_record_has_none() {
        let line = said(&Fallback::of_refusal(
            ErrorCode::ShellIntegrationUnsupported,
            &Shown::said(
                "no startup entry for zsh is installed, so the shell would never open its bridge \
                 to this session; run `kr shell install`, or create the session with --shell-mode \
                 native_compat",
            ),
            || true,
        ));
        assert!(line.ends_with("run kr shell install"), "{line}");
    }

    /// The code stands for start files that do not qualify in time, a replaced root shell and a
    /// shell with no package as well: where the record has an entry, `kr shell install` would change
    /// nothing, so the line is the refusal's own first line.
    #[test]
    fn the_same_refusal_with_an_entry_in_place_is_said_as_the_reason_it_gave() {
        let line = said(&Fallback::of_refusal(
            ErrorCode::ShellIntegrationUnsupported,
            &Shown::said("the root integration did not qualify within 30 seconds; closed"),
            || false,
        ));
        assert_eq!(
            line,
            "plain shell: KalaReach made no session (the root integration did not qualify within \
             30 seconds; closed)"
        );
        assert!(!line.contains("kr shell install"), "{line}");
    }

    #[test]
    fn another_refusal_is_its_first_line_cut_at_eighty_characters_with_dots() {
        let line = said(&Fallback::of_refusal(
            ErrorCode::PermissionDenied,
            &Shown::said("short reason\nwith a second line"),
            || unreachable!("another code does not ask about the startup entry"),
        ));
        assert_eq!(
            line,
            "plain shell: KalaReach made no session (short reason)"
        );
        let long = Fallback::of_refusal(
            ErrorCode::PermissionDenied,
            &Shown::said(concat!(
                "0123456789",
                "0123456789",
                "0123456789",
                "0123456789",
                "0123456789",
                "0123456789",
                "0123456789",
                "0123456789",
                "0123456789",
                "0123456789"
            )),
            || unreachable!("another code does not ask about the startup entry"),
        );
        let cut = said(&long);
        let kept = cut
            .strip_prefix("plain shell: KalaReach made no session (")
            .and_then(|rest| rest.strip_suffix("...)"))
            .expect("the reason is cut and closed with three dots");
        assert_eq!(kept.chars().count(), REASON_LIMIT);
    }

    #[test]
    fn a_line_of_exactly_the_limit_is_not_cut() {
        let exact = Shown::said(concat!(
            "0123456789",
            "0123456789",
            "0123456789",
            "0123456789",
            "0123456789",
            "0123456789",
            "0123456789",
            "0123456789"
        ));
        let line = exact.first_line_within(REASON_LIMIT).into_string();
        assert_eq!(line.chars().count(), REASON_LIMIT);
        assert!(!line.ends_with("..."));
    }

    fn here() -> Here {
        Here {
            at_a_terminal: true,
            in_the_background: false,
            as_root: false,
            attachment_variable: false,
            session_variable: false,
        }
    }

    #[test]
    fn a_window_at_a_terminal_outside_every_session_asks_for_a_session() {
        assert_eq!(first_step(here()), Step::MakeASession);
    }

    #[test]
    fn a_window_that_is_not_at_a_terminal_is_refused_and_given_no_shell() {
        let piped = Here {
            at_a_terminal: false,
            session_variable: true,
            as_root: true,
            ..here()
        };
        assert_eq!(first_step(piped), Step::NoTerminal);
    }

    #[test]
    fn the_background_the_root_account_and_an_attachment_get_the_plain_shell_with_no_probe() {
        for skipped in [
            Here {
                in_the_background: true,
                ..here()
            },
            Here {
                as_root: true,
                ..here()
            },
            Here {
                attachment_variable: true,
                session_variable: true,
                ..here()
            },
        ] {
            assert_eq!(first_step(skipped), Step::PlainShell, "{skipped:?}");
        }
    }

    #[test]
    fn the_session_variable_is_asked_about_and_only_a_stale_one_goes_on() {
        let named = Here {
            session_variable: true,
            ..here()
        };
        assert_eq!(first_step(named), Step::ProbeTheVariable);
        assert_eq!(after_the_probe(&Membership::Outside), Step::MakeASession);
        for answer in [
            Membership::Unknown(Shown::said("it did not answer in time")),
            Membership::Unreadable(Shown::said("the records cannot be read")),
        ] {
            assert_eq!(after_the_probe(&answer), Step::PlainShell);
        }
    }

    #[test]
    fn the_shell_is_the_environments_then_the_accounts_then_the_bourne_shell() {
        let runs = |path: &Path| path.starts_with("/usr/bin") || path == Path::new("/bin/sh");
        assert_eq!(
            shells(
                Some("/usr/bin/fish".into()),
                Some("/usr/bin/zsh".to_owned()),
                runs
            ),
            [
                PathBuf::from("/usr/bin/fish"),
                PathBuf::from("/usr/bin/zsh"),
                PathBuf::from("/bin/sh")
            ]
        );
        // A name that cannot be run, or is not absolute, is passed over.
        assert_eq!(
            shells(Some("/opt/gone/fish".into()), Some("zsh".to_owned()), runs),
            [PathBuf::from("/bin/sh")]
        );
        assert_eq!(
            shells(None, Some("/usr/bin/zsh".to_owned()), runs),
            [PathBuf::from("/usr/bin/zsh"), PathBuf::from("/bin/sh")]
        );
        // One that is named twice is tried once, and the Bourne shell is not repeated.
        assert_eq!(
            shells(Some("/bin/sh".into()), Some("/bin/sh".to_owned()), runs),
            [PathBuf::from("/bin/sh")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn this_process_always_has_a_shell_to_try() {
        let found = shells_of_this_process();
        assert_eq!(found.last(), Some(&PathBuf::from("/bin/sh")));
        assert!(found.iter().all(|shell| shell.is_absolute()));
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_cannot_be_run_is_not_executable() {
        assert!(!is_executable(Path::new("/definitely/not/a/shell")));
        assert!(!is_executable(Path::new("/")));
    }
}
