//! What a command prints.
//!
//! Two audiences, one set of facts. Text for a person is short and says what changed; `--json` is
//! the same information in a shape a script can read, with the stable error code and the exit code
//! a failure carries.
//!
//! Nothing here invents a status. A `native_compat` session is labelled as one everywhere it is
//! reported, because that label is the difference between a session that implements empty-prompt
//! Ctrl-D and one that does not.

use kr_client::shown;
use kr_client::shown::Shown;
use kr_protocol::attachment::{AttachMode, AttachmentSummary, TerminalPresentationMode};
use kr_protocol::desktop::{
    CapabilityChecks, CapabilityChecksState, CapabilityEvidenceSource, CapabilityRecord,
    CapabilityState, DesktopCapabilityReport, DesktopContext, EnvironmentCapabilitiesResult,
    SleepInhibitionSetting, SleepInhibitionState,
};
use kr_protocol::hostinfo::HostInfoResult;
use kr_protocol::root::{LaunchCommand, LaunchEditor, LaunchInput, ShellLaunchSurfaceResult};
use kr_protocol::scalars::TimestampMs;
use kr_protocol::session::{ClosureRecord, SessionState, SessionSummary};

use crate::doctor::content::Preview;
use crate::error::CliError;
use crate::output::{self, Asked, Document, Line, Request, left, right};
use crate::stdout_line;

/// How a command finished.
///
/// A command whose own result describes the failure reports it here rather than returning it, so
/// exactly one result reaches the caller and the exit status still says what happened.
#[derive(Debug)]
pub enum Completion {
    /// The command succeeded.
    Done,
    /// The command failed and has already written the result that says so.
    Reported(CliError),
    /// The command's session ended the way the person ended it, with a shell that exited, and the
    /// failure carries the shell's own exit status. It has been reported; unlike
    /// [`Self::Reported`], nothing about it is a reason to keep a window open.
    Ended(CliError),
}

/// Renders a failure as machine-readable output.
///
/// The message is what the failure says, which its type holds to a [`Shown`].
#[must_use]
pub fn failure(error: &CliError) -> Document {
    Document::new()
        .with("ok", false)
        .with("code", output::said(&error.code()))
        .with("message", error.machine_message())
        .with("exit_code", error.exit_code())
}

/// Renders a result that is also a failure: the result, with the failure's code, message and exit
/// status beside it and `ok` false.
#[must_use]
pub fn with_failure(mut document: Document, error: &CliError) -> Document {
    document.merge(failure(error));
    document
}

/// Writes one line on standard error.
///
/// Every failure, warning and notice this program writes there goes through here or through
/// [`failed`], and each is a [`Shown`]: this program's own words, values with nothing in them to
/// hide, and what a reducer or a door decided may be said. The one other thing written there is
/// the preview of a content export, by [`show_preview`].
///
/// A stream that refuses the line does not end the process: the failure is kept, and [`ending`]
/// says what could not be written once the command is done.
pub fn say(line: &Shown) {
    use std::io::Write as _;

    if ERROR_UNWRITTEN.get().is_some() {
        return;
    }
    if let Err(error) = writeln!(error_stream(), "{line}") {
        let _ = ERROR_UNWRITTEN.set(Shown::io(&error));
    }
}

/// Writes one line on standard error that a command must have shown before it goes on, and says
/// whether it was written: `false` when standard error refused it, now or an earlier line.
///
/// A command whose next step depends on the person having read the line (a request that quotes a
/// result the person was shown) does not take that step when this says `false`.
#[must_use]
pub fn shown_before_going_on(line: &Shown) -> bool {
    say(line);
    ERROR_UNWRITTEN.get().is_none()
}

/// The first failure to write standard error, kept until the command ends.
static ERROR_UNWRITTEN: std::sync::OnceLock<Shown> = std::sync::OnceLock::new();

/// Standard error, for a line.
#[cfg(not(test))]
fn error_stream() -> std::io::StderrLock<'static> {
    std::io::stderr().lock()
}

/// Standard error as a test sees it: the harness's capture of what `eprint!` writes, which the
/// stream itself does not reach.
#[cfg(test)]
fn error_stream() -> impl std::io::Write {
    struct Captured;

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            eprint!("{}", String::from_utf8_lossy(bytes));
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    Captured
}

/// Ends a command whose streams may have refused what it wrote, with the exit status it ends with.
///
/// A stream with no room left takes none of what is written to it, and the writes do not panic. The
/// command says what it could not write on the other stream, where it still can: standard output's
/// failure on standard error, and standard error's as a line on standard output. A command that had
/// already failed ends with its own failure; one that had not ends with the failure for the stream,
/// because it could not give the person what it had to say. The one exception is a pairing the host
/// committed (`hold_committed_result`): its status is that answer, and the failure to write is
/// said on the other stream beside it.
///
/// Standard output that belongs to a `--json` document or to a protocol's frames
/// ([`output::claim_for_a_document_or_protocol`]) takes no line of text: a reader of it would be
/// handed something that is neither. A refused standard error then says nothing more and changes no
/// status; the document or the frames are the command's whole result.
#[must_use]
pub fn ending(ended: std::process::ExitCode) -> std::process::ExitCode {
    let unwritten = if let Some(why) = output::unwritten_output() {
        let unwritten =
            CliError::Terminal(shown!("standard output could not be written: {}", *why));
        failed(&unwritten);
        unwritten
    } else if let Some(why) = ERROR_UNWRITTEN.get() {
        if output::is_claimed() {
            return ended;
        }
        let unwritten = CliError::Terminal(shown!("standard error could not be written: {}", *why));
        output::say(&shown!("kr: {}", unwritten));
        unwritten
    } else {
        return ended;
    };
    status_after_unwritten(ended, &unwritten)
}

/// The status a command ends with after a stream refused what it wrote: its own failure, else the
/// failure for the stream, else, when its result is a pairing the host committed, success. A program
/// that runs the command reads the status as that answer.
pub(crate) fn status_after_unwritten(
    ended: std::process::ExitCode,
    unwritten: &CliError,
) -> std::process::ExitCode {
    if ended == std::process::ExitCode::SUCCESS
        && !RESULT_COMMITTED.load(std::sync::atomic::Ordering::SeqCst)
    {
        std::process::ExitCode::from(unwritten.exit_code())
    } else {
        ended
    }
}

/// Whether the command's result is a pairing the host committed.
static RESULT_COMMITTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says that the command's result is a pairing the host committed, so that a stream that could not
/// be written to does not change the status that result ends with. The proof is made in one place,
/// where the pairing is known to be committed.
pub(crate) fn hold_committed_result(_committed: &crate::pair::guided::Committed) {
    RESULT_COMMITTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// The cases that set or read the committed-result flag take turns on this lock.
#[cfg(test)]
static COMMITTED_RESULT_CASES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What a case holds for its whole body while it sets or reads the committed-result flag: no other
/// such case runs meanwhile, the flag is clear when the case starts, and it is put back when the case
/// ends, however it ends. The order of the cases does not matter.
#[cfg(test)]
pub(crate) struct CommittedResultAlone {
    _turn: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for CommittedResultAlone {
    fn drop(&mut self) {
        RESULT_COMMITTED.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Waits for the turn of a case that sets or reads the committed-result flag, and clears the flag.
#[cfg(test)]
pub(crate) fn committed_result_alone() -> CommittedResultAlone {
    let turn = COMMITTED_RESULT_CASES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    RESULT_COMMITTED.store(false, std::sync::atomic::Ordering::SeqCst);
    CommittedResultAlone { _turn: turn }
}

/// Prints the preview of a content export on standard error, and flushes it.
///
/// This is the one place content a person asked to read reaches the error stream. The export's
/// preview goes there so that `--json` keeps standard output for its document, and the command
/// prints it before it writes anything. It takes a [`Preview`], which only the export builds, and
/// a failure to write or flush it is the command's failure: nothing is written after a preview
/// the person could not be shown.
///
/// # Errors
///
/// Returns an error when the preview cannot be written or flushed.
pub fn show_preview(preview: &Preview) -> Result<(), CliError> {
    write_preview(&mut std::io::stderr().lock(), preview)
}

/// Writes a preview's lines on `writer` and flushes it: [`show_preview`] on the error stream, and
/// the crate's tests on writers that fail part of the way or when they are flushed.
///
/// # Errors
///
/// Returns an error when a line cannot be written or the writer cannot be flushed.
pub(crate) fn write_preview(
    writer: &mut impl std::io::Write,
    preview: &Preview,
) -> Result<(), CliError> {
    let unwritten = |error: std::io::Error| {
        CliError::Terminal(shown!(
            "the content could not be shown, so nothing was written: {}",
            Shown::io(&error)
        ))
    };
    for line in preview.lines() {
        output::write_line(writer, line).map_err(unwritten)?;
    }
    writer.flush().map_err(unwritten)
}

/// Whether standard error is a terminal: whether a person is there to be shown a preview.
#[must_use]
pub fn is_terminal() -> bool {
    use std::io::IsTerminal as _;

    std::io::stderr().is_terminal()
}

/// Reports a failure on standard error, as `kr: ` and what the failure says.
pub fn failed(error: &CliError) {
    say(&shown!("kr: {}", *error));
}

/// Writes the one byte that tells the process that started this one that it is ready, on standard
/// error, which that process reads as a pipe rather than as text.
///
/// # Errors
///
/// Returns the failure to write or flush the byte.
pub fn ready(byte: u8) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut pipe = std::io::stderr();
    pipe.write_all(&[byte])?;
    pipe.flush()
}

/// Renders one session.
#[must_use]
pub fn session(summary: &SessionSummary) -> Document {
    Document::new()
        .with("session_id", output::said(&summary.session_id))
        .with("display_number", summary.display_number.get())
        .with("environment_id", output::said(&summary.environment_id))
        .with("state", summary.state.as_str())
        .with("shell_mode", summary.shell_mode.as_str())
        .with("shell", Asked::text(Request::Sessions, &summary.shell_path))
        .with("cwd", Asked::text(Request::Sessions, &summary.cwd))
        .with("dimensions", dimensions(summary.dimensions))
        .with("attachments", summary.attachment_count.get())
        // The program in the session's foreground, null when no application holds it.
        .with(
            "application",
            summary
                .application
                .as_deref()
                .map(|name| Asked::text(Request::Sessions, name)),
        )
        .with("worker_profile", summary.worker_profile.as_str())
        // The desktop this session's processes run on, which is not the terminal it is shown in.
        // A session with no desktop says so with nulls rather than with a placeholder.
        .with(
            "desktop",
            Document::new()
                .with(
                    "desktop_session_id",
                    summary
                        .desktop
                        .desktop_session_id
                        .as_ref()
                        .map(|desktop| Asked::text(Request::Sessions, &desktop.to_string())),
                )
                .with(
                    "login_generation",
                    summary
                        .desktop
                        .login_generation
                        .as_ref()
                        .map(|value| value.get()),
                ),
        )
        .with("created_at_ms", summary.created_at_ms.get())
        .with("closure", summary.closure.as_ref().map(closure))
}

/// Renders a size as its columns and rows.
#[must_use]
pub fn dimensions(dimensions: kr_protocol::session::Dimensions) -> Document {
    Document::new()
        .with("columns", dimensions.columns())
        .with("rows", dimensions.rows())
}

/// The kinds of resource a closure record says survived, as a worker and this host's daemon write
/// them. Any other kind is replaced.
const SURVIVING_KINDS: [&str; 5] = [
    "process",
    "unestablished",
    "unaccounted_worker",
    "left_for_a_daemon",
    "external",
];

/// Renders a session's closure record, whole: how it closed, what it terminated and what survived
/// it.
///
/// A process's name is the session's own, shown to the person who asked about the session; what a
/// surviving resource's detail says is the host's sentence, said as its class and its length.
///
/// A record that was held to a budget lists some of its entries and counts the rest. `surviving`
/// lists the resources the record names, and `not_listed` says how many entries the record only
/// counts; it is there only for a record that counts any.
#[must_use]
pub fn closure(record: &ClosureRecord) -> Document {
    let document = closure_listed(record);
    match record.omitted() {
        Some(omitted) => document.with(
            "not_listed",
            shown!(
                "closure entries listed: {}; not listed: {} of the ended processes and {} of the \
                 other entries",
                (record.terminated.len() + record.survivors().len()) as u64,
                crate::shown::carried(
                    kr_protocol::hostinfo::export::ContentClass::Number,
                    &omitted.ended.to_string()
                ),
                crate::shown::carried(
                    kr_protocol::hostinfo::export::ContentClass::Number,
                    &omitted.other.to_string()
                ),
            ),
        ),
        None => document,
    }
}

/// The members of a closure's document that the record lists.
fn closure_listed(record: &ClosureRecord) -> Document {
    Document::new()
        .with("session_id", output::said(&record.session_id))
        .with("session_epoch", output::said(&record.session_epoch))
        .with(
            "terminated",
            record
                .terminated
                .iter()
                .map(|process| {
                    Document::new()
                        .with("pid", process.identity.pid.get())
                        .with(
                            "start",
                            Document::new()
                                .with("pid", output::said(&process.identity.pid))
                                .with("source", crate::shown::wire_word(process.identity.source))
                                .with("start_value", output::said(&process.identity.start_value)),
                        )
                        .with(
                            "name",
                            process
                                .name
                                .as_ref()
                                .map(|name| Asked::text(Request::Sessions, name)),
                        )
                        .with("forced", process.forced)
                })
                .collect::<Vec<_>>(),
        )
        .with(
            "surviving",
            record
                .survivors()
                .iter()
                .map(|resource| {
                    Document::new()
                        .with("kind", surviving_kind(&resource.kind))
                        .with(
                            "detail",
                            crate::shown::exported("SurvivingResource", "detail", &resource.detail),
                        )
                })
                .collect::<Vec<_>>(),
        )
        .with("reason", record.reason.as_str())
        .with(
            "exit_code",
            record.root_exit_code.as_ref().map(|code| code.get()),
        )
        .with("signal", Shown::signal(record))
        .with(
            "ownership_coverage",
            match record.ownership_coverage {
                kr_protocol::session::OwnershipCoverage::Complete => "complete",
                kr_protocol::session::OwnershipCoverage::Incomplete => "incomplete",
            },
        )
        .with("durability", durability_word(record.durability))
        .with("closed_at_ms", record.closed_at_ms.get())
}

/// What kind of resource survived a session: one of the kinds a worker and this host write, or a
/// placeholder.
fn surviving_kind(kind: &str) -> Shown {
    SURVIVING_KINDS
        .iter()
        .find(|known| **known == kind)
        .map_or_else(
            || Shown::said("[a resource kind]"),
            |known| Shown::said(known),
        )
}

/// The word a record's durability goes by.
#[must_use]
pub const fn durability_word(durability: kr_protocol::session::Durability) -> &'static str {
    match durability {
        kr_protocol::session::Durability::Durable => "durable",
        kr_protocol::session::Durability::Volatile => "volatile",
    }
}

/// Renders one session as a line for a person.
#[must_use]
pub fn session_line(summary: &SessionSummary) -> Line {
    let state = match summary.state {
        SessionState::Creating => "creating",
        SessionState::Live => "live",
        SessionState::Closing => "closing",
        SessionState::Closed => "closed",
    };
    // The application is the name of a program, which the person who asked for the list is shown,
    // with anything a terminal would act on or hide written out; a session with none in its
    // foreground has a dash in its column.
    let application = Asked::text(
        Request::Sessions,
        &summary
            .application
            .as_deref()
            .map_or_else(|| "-".to_owned(), crate::share::visibly),
    );
    stdout_line!(
        "{}  {} {} {}x{} {} attachment{}  {}  {}",
        right(4, &summary.display_number.get()),
        left(8, &state),
        left(14, &summary.shell_mode.as_str()),
        right(4, &summary.dimensions.columns()),
        left(4, &summary.dimensions.rows()),
        summary.attachment_count.get(),
        if summary.attachment_count.get() == 1 {
            ""
        } else {
            "s"
        },
        left(14, &application),
        Asked::text(Request::Sessions, &summary.shell_path),
    )
}

/// Renders the host's own state.
#[must_use]
pub fn host(info: &HostInfoResult) -> Document {
    Document::new()
        .with(
            "build_id",
            crate::shown::build_identity(&info.build_id.to_string()),
        )
        .with(
            "protocol_version",
            shown!(
                "{}.{}",
                info.protocol_version.major,
                info.protocol_version.minor
            ),
        )
        .with("environment_id", output::said(&info.environment_id))
        .with("generation", info.generation.get())
        .with("live_sessions", info.live_sessions.get())
        .with("session_limit", info.session_limit.get())
        .with("started_at_ms", info.started_at_ms.get())
        .with(
            "default_worker_profile",
            info.default_worker_profile.as_str(),
        )
        .with("power", power(&info.power))
}

/// Renders what the host's sleep inhibition is doing.
///
/// The assertion's name and why none is held are the host's text, said as their class and length.
#[must_use]
pub fn power(state: &SleepInhibitionState) -> Document {
    Document::new()
        .with("setting", state.setting.as_str())
        .with("active", state.active)
        .with(
            "reason",
            state.reason.as_ref().map(|reason| reason.as_str()),
        )
        .with("mechanism", state.mechanism.as_str())
        .with("power_source", state.power_source.as_str())
        .with("sessions_with_work", state.sessions_with_work.get())
        .with("pending_requests", state.pending_requests.get())
        .with("since_ms", state.since_ms.as_ref().map(|since| since.get()))
        .with(
            "holder",
            state
                .holder
                .as_ref()
                .map(|holder| crate::shown::exported("SleepInhibitionState", "holder", holder)),
        )
        .with(
            "withheld_reason",
            state.withheld_reason.as_ref().map(|reason| {
                crate::shown::exported("SleepInhibitionState", "withheld_reason", reason)
            }),
        )
        .with("description", power_line(state))
}

/// The document `kr host power --json` writes.
///
/// The setting reads `off` for the default and for a chosen `off` alike, so `setting_declared` is
/// what tells them apart: true where the configuration declares a value, false where it is the
/// default, and `null` where the configuration could not be read and says nothing of the setting.
#[must_use]
pub fn power_report(
    environment_id: Shown,
    setting_declared: Option<bool>,
    power: Document,
) -> Document {
    Document::new()
        .with("ok", true)
        .with("environment_id", environment_id)
        .with("setting_declared", setting_declared)
        .with("power", power)
}

/// The line host status and `kr status` print about sleep, in the words the power state describes
/// itself with. The assertion's name and what the platform said about holding none are the
/// platform's text, said as their class and length; why none is held is said in this build's own
/// words, from what the state says of itself.
#[must_use]
pub fn power_line(state: &SleepInhibitionState) -> Shown {
    if state.active {
        let reason = state
            .reason
            .as_ref()
            .map_or("work the host has admitted", |reason| reason.describe());
        let holder = state.holder.as_ref().map_or_else(
            || Shown::said("an assertion"),
            |holder| crate::shown::exported("SleepInhibitionState", "holder", holder),
        );
        return shown!(
            "sleep inhibited ({}): {}, held as {} on {} power",
            state.setting.as_str(),
            reason,
            holder,
            state.power_source.as_str()
        );
    }
    match state.setting {
        SleepInhibitionSetting::Off => Shown::said("sleep policy unchanged (off)"),
        setting => shown!(
            "sleep policy unchanged ({}): {}",
            setting.as_str(),
            unheld_reason(state)
        ),
    }
}

/// What the line says when the setting covers the power source and nothing the host has justifies
/// an assertion.
pub const NOTHING_JUSTIFIES_AN_ASSERTION: &str = "nothing currently justifies an assertion";

/// What the line says when work justifies an assertion and the platform held none, before the
/// platform's own words about it.
pub const PLATFORM_HELD_NOTHING: &str = "the platform did not hold an assertion";

/// Why a host that is to stay awake for its work holds no assertion.
///
/// Said from the state's typed members: the host's own sentence arrives as text, and text that
/// arrived is said as its class and length, which would leave a person unable to read why. The
/// reasons are the three the host has: the power source the setting does not cover, no work that
/// justifies one, and a platform that held nothing for work that does.
fn unheld_reason(state: &SleepInhibitionState) -> Shown {
    if !state.setting.permits(state.power_source) {
        return shown!(
            "this setting keeps the host awake on mains power only, and it is on {} power",
            state.power_source.as_str()
        );
    }
    if state.sessions_with_work.get() == 0 && state.pending_requests.get() == 0 {
        return Shown::said(NOTHING_JUSTIFIES_AN_ASSERTION);
    }
    state.withheld_reason.as_ref().map_or_else(
        || Shown::said(PLATFORM_HELD_NOTHING),
        |platform| {
            shown!(
                "{}: {}",
                PLATFORM_HELD_NOTHING,
                crate::shown::exported("SleepInhibitionState", "withheld_reason", platform)
            )
        },
    )
}

/// Renders one desktop execution context.
///
/// The desktop's identifier and the account it belongs to are the session's own, shown to the
/// person who asked; the platform's session name and the compositor's are the host's text, said as
/// their class and length.
#[must_use]
pub fn desktop(context: &DesktopContext) -> Document {
    Document::new()
        .with(
            "desktop_session_id",
            context
                .desktop_session_id
                .as_ref()
                .map(|desktop| Asked::text(Request::Sessions, &desktop.to_string())),
        )
        .with("kind", context.kind.as_str())
        .with(
            "platform_session",
            context.platform_session.as_ref().map(|session| {
                crate::shown::exported("DesktopContext", "platform_session", session)
            }),
        )
        .with(
            "login_generation",
            context.login_generation.as_ref().map(|value| value.get()),
        )
        .with("generation_source", context.generation_source.as_str())
        .with("os_user", Asked::text(Request::Sessions, &context.os_user))
        .with("uid", context.uid.as_ref().map(|uid| uid.get()))
        .with("graphic_access", context.graphic_access)
        .with("remote", context.remote)
        .with("availability", context.availability.as_str())
        .with("container", context.container.as_str())
        .with("display_server", context.display_server.as_str())
        .with(
            "compositor",
            context.compositor.as_ref().map(|compositor| {
                crate::shown::exported("DesktopContext", "compositor", compositor)
            }),
        )
        .with("worker_profile", context.worker_profile.as_str())
}

/// Renders one capability record.
///
/// The binary it was established about is said whole: it is what `kr doctor` was asked to
/// diagnose. The facility's identity and the reason a person is given are the host's text.
#[must_use]
pub fn capability(record: &CapabilityRecord) -> Document {
    Document::new()
        .with(
            "capability",
            crate::shown::exported(
                "CapabilityRecord",
                "capability",
                &record.capability.to_string(),
            ),
        )
        .with("version", record.version.get())
        .with("revision", record.revision.get())
        .with("state", record.state.as_str())
        .with("evidence_source", record.evidence_source.as_str())
        .with(
            "binary",
            record
                .identity
                .binary
                .as_ref()
                .map(|binary| Asked::text(Request::Diagnostics, binary)),
        )
        .with(
            "facility_identity",
            record
                .identity
                .version
                .as_ref()
                .map(crate::shown::host_text),
        )
        .with(
            "profile",
            record
                .identity
                .profile
                .as_ref()
                .map(|profile| profile.as_str()),
        )
        .with(
            "invalidation",
            record
                .invalidation
                .iter()
                .map(|trigger| trigger.as_str())
                .collect::<Vec<_>>(),
        )
        .with(
            "disabled_reason",
            record.disabled_reason.as_ref().map(crate::shown::host_text),
        )
        .with("observed_at_ms", record.observed_at_ms.get())
}

/// Renders a desktop and what may be done on it.
#[must_use]
pub fn desktop_capabilities(report: &DesktopCapabilityReport) -> Document {
    Document::new()
        .with("desktop", desktop(&report.desktop))
        .with(
            "capabilities",
            report.records.iter().map(capability).collect::<Vec<_>>(),
        )
}

/// Renders what one environment can currently do.
#[must_use]
pub fn environment_capabilities(result: &EnvironmentCapabilitiesResult) -> Document {
    Document::new()
        .with("environment_id", output::said(&result.environment_id))
        .with(
            "default_worker_profile",
            result.default_worker_profile.as_str(),
        )
        .with("desktop", desktop_capabilities(&result.desktop))
        .with(
            "persistence",
            result
                .persistence
                .iter()
                .map(|entry| {
                    Document::new()
                        .with("profile", entry.profile.as_str())
                        .with("persistence", entry.persistence.as_str())
                        .with("mechanism", crate::shown::host_text(entry.mechanism()))
                        .with("detail", crate::shown::host_text(entry.detail()))
                })
                .collect::<Vec<_>>(),
        )
        .with("power", power(&result.power))
}

/// Renders the execution context a session is about to be created in.
///
/// It is printed before the request is sent, because which desktop a command will be able to
/// reach is the kind of thing a person wants to know before a shell starts rather than after.
#[must_use]
pub fn execution_context_line(
    profile: kr_protocol::identity::WorkerProfile,
    chosen: bool,
) -> Shown {
    shown!(
        "execution context {} ({})",
        profile.as_str(),
        if chosen {
            "chosen"
        } else {
            "this host's default"
        }
    )
}

/// Renders the desktop this environment has as a line for a person.
#[must_use]
pub fn desktop_summary_line(report: &DesktopCapabilityReport) -> Line {
    let desktop = &report.desktop;
    let Some(name) = desktop.desktop_session_id.as_ref() else {
        return stdout_line!("no graphical login session, so no desktop to bind a session to");
    };
    let unavailable = report
        .records
        .iter()
        .filter(|record| !record.state.is_available())
        .count();
    stdout_line!(
        "desktop {} ({}, {}; capabilities ready or passed: {} of {})",
        Asked::text(Request::Sessions, &name.to_string()),
        desktop.display_server.as_str(),
        desktop.availability.as_str(),
        report.records.len() - unavailable,
        report.records.len()
    )
}

/// Renders where the disclosed checks stand as one line for a person: whether they ran, and when.
///
/// A run that failed says why in the words the command that runs them uses, and a run the host
/// gave no time for says that it did not.
#[must_use]
pub fn checks_line(checks: &CapabilityChecks) -> Line {
    let at = |time: Option<&TimestampMs>| match time {
        Some(time) => shown!("{}", crate::shown::local_moment(time.get())),
        None => Shown::said("an unknown time"),
    };
    let ended = at(checks
        .finished_at_ms
        .as_ref()
        .or(checks.started_at_ms.as_ref()));
    match checks.state {
        CapabilityChecksState::NotRun => stdout_line!(
            "desktop checks: not run since this host started. Run `kr host desktop-checks`."
        ),
        CapabilityChecksState::Running => stdout_line!(
            "desktop checks: running since {}.",
            at(checks.started_at_ms.as_ref())
        ),
        CapabilityChecksState::Current => stdout_line!("desktop checks: ran at {}.", ended),
        CapabilityChecksState::Stale => stdout_line!(
            "desktop checks: ran at {}. Since then something they ran against changed (a login, a \
             session, an update or a tool), so their findings are withdrawn. Run \
             `kr host desktop-checks` again.",
            ended
        ),
        CapabilityChecksState::Failed => stdout_line!(
            "desktop checks: failed at {}. {}",
            ended,
            crate::desktop_checks::failure_words(checks.failure.as_ref())
        ),
    }
}

/// Renders where each listed session's `PATH`, locale and directory came from, one line each, in
/// the closed words the worker said them in, and what was not heard.
///
/// `listed` is the live sessions the host listed, or `None` where the list was not read, and
/// `held` is how many sessions the host counts, which is read before the list is and which a close
/// between the two reads can change: sessions it counted that the list did not show are counted
/// here rather than left out without a word.
#[must_use]
pub fn session_environment_lines(listed: Option<&[SessionSummary]>, held: u64) -> Vec<Shown> {
    let Some(listed) = listed else {
        return vec![Shown::said(
            "the sessions were not read, so where each one's environment came from is not known",
        )];
    };
    let mut lines: Vec<Shown> = listed
        .iter()
        .map(|session| match session.environment_sources {
            Some(sources) => shown!(
                "session {}: environment path={} locale={} directory={}",
                session.display_number.get(),
                sources.path.as_str(),
                sources.locale.as_str(),
                sources.cwd.as_str()
            ),
            None => shown!(
                "session {}: where its environment came from is not known",
                session.display_number.get()
            ),
        })
        .collect();
    match held.saturating_sub(listed.len() as u64) {
        0 => {}
        1 => lines.push(Shown::said(
            "1 session the host counted is not in the list, which can be one that ended between \
             the two reads",
        )),
        unlisted => lines.push(shown!(
            "{} sessions the host counted are not in the list, which can be sessions that ended \
             between the two reads",
            unlisted
        )),
    }
    lines
}

/// The same as [`session_environment_lines`], for a script.
#[must_use]
pub fn session_environments(listed: Option<&[SessionSummary]>, held: u64) -> Document {
    let Some(listed) = listed else {
        return Document::new().with("read", false);
    };
    Document::new()
        .with("read", true)
        .with(
            "sessions",
            listed
                .iter()
                .map(|session| {
                    let document =
                        Document::new().with("display_number", session.display_number.get());
                    match session.environment_sources {
                        Some(sources) => document
                            .with("path", sources.path.as_str())
                            .with("locale", sources.locale.as_str())
                            .with("directory", sources.cwd.as_str()),
                        None => document,
                    }
                })
                .collect::<Vec<_>>(),
        )
        .with("unlisted", held.saturating_sub(listed.len() as u64))
}

/// Renders what a logout does to each execution profile, one line each.
#[must_use]
pub fn persistence_lines(persistence: &[kr_protocol::desktop::ProfilePersistence]) -> Vec<Shown> {
    persistence
        .iter()
        .map(|entry| {
            shown!(
                "a {} session at logout: {} ({})",
                entry.profile.as_str(),
                entry.persistence.as_str(),
                crate::shown::host_text(entry.mechanism())
            )
        })
        .collect()
}

/// Renders each capability of one desktop as a line for a person: the reason a person is given
/// where there is one, and otherwise the binary it was established about.
///
/// A result that a disclosed check produced says that it passed or that it failed, and when its
/// own check ended, in the place of its state word. Every other record keeps its state word and no
/// time: nothing was run for it, or a platform answered, which is made again at each read.
#[must_use]
pub fn capability_lines(report: &DesktopCapabilityReport) -> Vec<Line> {
    report
        .records
        .iter()
        .map(|record| {
            let capability = crate::shown::exported(
                "CapabilityRecord",
                "capability",
                &record.capability.to_string(),
            );
            let state = state_column(record);
            match (
                record.disabled_reason.as_ref(),
                record.identity.binary.as_ref(),
            ) {
                (Some(reason), _) => stdout_line!(
                    "  {} {} {}",
                    left(26, &capability),
                    left(24, &state),
                    crate::shown::host_text(reason)
                ),
                (None, Some(binary)) => stdout_line!(
                    "  {} {} {}",
                    left(26, &capability),
                    left(24, &state),
                    Asked::text(Request::Diagnostics, binary)
                ),
                (None, None) => stdout_line!(
                    "  {} {} no facility named",
                    left(26, &capability),
                    left(24, &state)
                ),
            }
        })
        .collect()
}

/// What a capability's line says in the column of its state: that its check passed or failed and
/// when, where a disclosed check produced the result, and its state word otherwise.
fn state_column(record: &CapabilityRecord) -> Line {
    let at = crate::shown::local_moment(record.observed_at_ms.get());
    match (record.evidence_source, record.state) {
        (CapabilityEvidenceSource::DisclosedProbe, CapabilityState::QualifiedAvailable) => {
            stdout_line!("passed at {}", at)
        }
        (
            CapabilityEvidenceSource::DisclosedProbe,
            CapabilityState::PermissionRequired
            | CapabilityState::TemporarilyUnavailable
            | CapabilityState::Incompatible,
        ) => stdout_line!("failed at {}:", at),
        _ => stdout_line!("{}", record.state.as_str()),
    }
}

/// Renders the desktop a session runs on as a line for a person.
#[must_use]
pub fn desktop_line(summary: &SessionSummary) -> Line {
    match summary.desktop.desktop_session_id.as_ref() {
        Some(desktop) => stdout_line!(
            "execution context {}: desktop {}",
            summary.worker_profile.as_str(),
            Asked::text(Request::Sessions, &desktop.to_string())
        ),
        None => stdout_line!(
            "execution context {}: no desktop, and none of a desktop's handles",
            summary.worker_profile.as_str()
        ),
    }
}

/// Renders each terminal attachment's presentation and the reason for it.
///
/// Section 8 asks `kr status` to report each terminal attachment's mode and its reason. An
/// attachment that is not a terminal has neither and is left out. A viewport whose worker gave no
/// reason, which a worker built before reasons existed does, says so with a null. The terminal's
/// type is one of the terminfo names this build lists, or its placeholder.
#[must_use]
pub fn terminal_attachments(attachments: &[AttachmentSummary]) -> Vec<Document> {
    attachments
        .iter()
        .filter(|summary| summary.mode == AttachMode::Terminal)
        .map(|summary| {
            Document::new()
                .with("attachment_id", output::said(&summary.attachment_id))
                .with(
                    "presentation",
                    summary.presentation.as_ref().map(|mode| mode.as_str()),
                )
                .with(
                    "presentation_reason",
                    summary.presentation_reason.map(|reason| reason.as_str()),
                )
                .with(
                    "dimensions",
                    summary.dimensions.as_ref().copied().map(dimensions),
                )
                .with(
                    "terminal_profile_id",
                    summary
                        .terminal_profile_id
                        .as_ref()
                        .map(|name| Shown::terminfo(name)),
                )
        })
        .collect()
}

/// Renders each terminal attachment's presentation and its reason as a line for a person.
#[must_use]
pub fn terminal_attachment_lines(attachments: &[AttachmentSummary]) -> Vec<Shown> {
    attachments
        .iter()
        .filter(|summary| summary.mode == AttachMode::Terminal)
        .map(|summary| {
            let presented = match (
                summary.presentation.as_ref().copied(),
                summary.presentation_reason,
            ) {
                (Some(TerminalPresentationMode::Direct), _) => Shown::said("direct"),
                (Some(TerminalPresentationMode::Viewport), Some(reason)) => {
                    shown!("viewport ({}): {}", reason.as_str(), reason.describe())
                }
                (Some(TerminalPresentationMode::Viewport), None) => {
                    Shown::said("viewport, with no reason reported by this session's worker")
                }
                (None, _) => Shown::said("no presentation reported"),
            };
            shown!("attachment {}: {}", summary.attachment_id, presented)
        })
        .collect()
}

/// Renders a session's launch surface as the worker answered it: whether a launch could be made
/// at the session's editor now, who holds its input, the shell's name and what the host offers.
///
/// The editor, the input and the shell are words of the protocol and counters, written as it
/// encodes them. An offer's package and label are content the person asked to read, and so are the
/// words of its command.
#[must_use]
pub fn launch_surface(surface: &ShellLaunchSurfaceResult) -> Document {
    Document::new()
        .with("session_id", output::closed(&surface.session_id))
        .with("editor", output::closed(&surface.editor))
        .with("input", output::closed(&surface.input))
        .with("shell", output::closed(&surface.shell))
        .with(
            "offers",
            surface
                .offers
                .iter()
                .map(|offer| {
                    Document::new()
                        .with(
                            "plugin_id",
                            Asked::text(Request::Sessions, offer.plugin_id.as_str()),
                        )
                        .with("label", Asked::text(Request::Sessions, &offer.label))
                        .with("command", launch_command(&offer.command))
                })
                .collect::<Vec<_>>(),
        )
}

/// What a launch offer sends, in the shape the protocol gives it.
fn launch_command(command: &LaunchCommand) -> Document {
    match command {
        LaunchCommand::Arguments(words) => Document::new().with(
            "arguments",
            words
                .iter()
                .map(|word| Asked::text(Request::Sessions, word))
                .collect::<Vec<_>>(),
        ),
        LaunchCommand::QuotedCommand(text) => {
            Document::new().with("quoted_command", Asked::text(Request::Sessions, text))
        }
    }
}

/// Renders a session's launch surface as a line for a person: whether the editor is verified, who
/// holds the input, and the commands the host offers.
///
/// A verified editor is named by the prompt and the revisions a launch would quote; one that is not
/// is named by the protocol's word for why. An input no connection holds is free, and the line
/// never says it is held here: `kr status` holds no attachment.
#[must_use]
pub fn launch_surface_line(surface: &ShellLaunchSurfaceResult) -> Line {
    let editor = match &surface.editor {
        LaunchEditor::Verified {
            prompt_generation,
            buffer_revision,
            cwd_revision,
        } => shown!(
            "verified at prompt {} (buffer {}, directory {})",
            output::closed_word(&prompt_generation.0),
            output::closed_word(&buffer_revision.0),
            output::closed_word(&cwd_revision.0)
        ),
        LaunchEditor::Unverified { reason } => {
            shown!("not verified ({})", output::closed_word(reason))
        }
    };
    let input = Shown::said(match surface.input {
        LaunchInput::HeldHere => "held here",
        LaunchInput::HeldElsewhere => "held elsewhere",
        LaunchInput::Free => "free",
        LaunchInput::Withheld => "withheld from this connection",
    });
    let offered: Vec<&str> = surface
        .offers
        .iter()
        .map(|offer| match &offer.command {
            LaunchCommand::Arguments(words) => words.first().map_or("", String::as_str),
            LaunchCommand::QuotedCommand(text) => text.as_str(),
        })
        .collect();
    let offers = if offered.is_empty() {
        stdout_line!("none")
    } else {
        stdout_line!("{}", Asked::text(Request::Sessions, &offered.join(", ")))
    };
    stdout_line!(
        "launch surface: {}; input {}; offers {}",
        editor,
        input,
        offers
    )
}

#[cfg(test)]
mod tests {
    use kr_client::shown::Said as _;
    use kr_protocol::desktop::{
        CapabilityChecksFailure, CapabilityChecksState, CapabilityEvidenceSource, CapabilityState,
        capabilities,
    };
    use kr_protocol::hostinfo::export::{ContentClass, Sentence};
    use kr_protocol::ids::{CapabilityId, DesktopSessionId};
    use kr_protocol::scalars::{Nullable, TimestampMs};
    use serde_json::{Value, json};

    use super::*;
    use crate::output::planted::{
        only_asked, only_asked_lines, only_asked_or_host_text, planted, planted_text,
    };
    use crate::shown::local_moment;
    use crate::shown::marker::MARKER;

    /// A stream that could not be written to changes the status of a command that succeeded to the
    /// failure for the stream, and leaves the status of a command that failed as it was. A pairing
    /// the host committed is the exception, which the guided pairing's cases show.
    #[test]
    fn a_failed_write_changes_the_status_of_a_command_that_did_not_commit() {
        let _alone = committed_result_alone();
        let unwritten = CliError::Terminal(Shown::said("standard output could not be written"));
        assert_eq!(unwritten.exit_code(), 6);
        assert_eq!(
            status_after_unwritten(std::process::ExitCode::SUCCESS, &unwritten),
            std::process::ExitCode::from(unwritten.exit_code()),
            "a command that did not commit ends with the failure for the stream"
        );
        assert_eq!(
            status_after_unwritten(std::process::ExitCode::from(10), &unwritten),
            std::process::ExitCode::from(10),
            "a command that failed keeps its own failure"
        );
    }

    #[test]
    fn a_failure_carries_its_code_and_exit_status() {
        let error = CliError::AmbiguousSession(Shown::said("3"));
        let value = failure(&error).json();
        assert_eq!(value["ok"], json!(false));
        assert_eq!(value["code"], json!("AMBIGUOUS_SESSION"));
        assert_eq!(value["message"], json!(error.said().as_str()));
        assert_eq!(value["exit_code"], json!(5));
    }

    /// KR-REQ-23.57: what a person is told of a refusal leaves the code out, and a `--json` failure
    /// keeps it, in its own field and in the message it has always carried.
    #[test]
    fn a_refusal_keeps_its_code_and_its_message_in_a_json_failure() {
        let error = CliError::Refused(kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::PairingRejected,
            "that invitation has ended",
        ));
        let value = failure(&error).json();
        assert_eq!(value["ok"], json!(false));
        assert_eq!(value["code"], json!("PAIRING_REJECTED"));
        assert_eq!(
            value["message"],
            json!("PAIRING_REJECTED: that invitation has ended")
        );
        assert_eq!(value["exit_code"], json!(8));
        let said = error.said();
        assert!(!said.as_str().contains("PAIRING_REJECTED"), "{said}");
    }

    #[test]
    fn the_execution_context_is_named_before_a_session_is_created() {
        let chosen =
            execution_context_line(kr_protocol::identity::WorkerProfile::DesktopBound, true);
        assert_eq!(chosen.as_str(), "execution context desktop_bound (chosen)");
        let defaulted =
            execution_context_line(kr_protocol::identity::WorkerProfile::HeadlessUser, false);
        assert_eq!(
            defaulted.as_str(),
            "execution context headless_user (this host's default)"
        );
    }

    #[test]
    fn a_session_says_which_desktop_it_runs_on_or_that_it_has_none() {
        let mut summary = summary_for_tests();
        assert_eq!(
            desktop_line(&summary).text(),
            "execution context headless_user: no desktop, and none of a desktop's handles"
        );
        assert!(
            session(&summary).json()["desktop"]["desktop_session_id"].is_null(),
            "a session with no desktop says so with a null"
        );

        summary.worker_profile = kr_protocol::identity::WorkerProfile::DesktopBound;
        summary.desktop = kr_protocol::identity::DesktopBinding {
            desktop_session_id: kr_protocol::scalars::Nullable::some(
                kr_protocol::ids::DesktopSessionId::new(
                    "macos_security_session:uid=501:session=100019:generation=7:boot=ab",
                )
                .expect("a name"),
            ),
            login_generation: kr_protocol::scalars::Nullable::some(kr_protocol::scalars::U64::new(
                7,
            )),
        };
        assert_eq!(
            desktop_line(&summary).text(),
            "execution context desktop_bound: desktop \
             macos_security_session:uid=501:session=100019:generation=7:boot=ab"
        );
        assert_eq!(
            session(&summary).json()["desktop"]["login_generation"],
            json!(7),
            "the generation is reported beside the name"
        );
    }

    fn summary_for_tests() -> SessionSummary {
        SessionSummary {
            session_id: kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::NIL),
            session_epoch: kr_protocol::ids::SessionEpoch::V1,
            environment_id: kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::NIL),
            display_number: kr_protocol::session::DisplayNumber::new(3),
            state: SessionState::Live,
            shell_mode: kr_protocol::session::ShellMode::NativeCompat,
            shell_path: "/bin/zsh".to_owned(),
            cwd: "/tmp".to_owned(),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            desktop: kr_protocol::identity::DesktopBinding::none(),
            created_at_ms: kr_protocol::scalars::TimestampMs::new(1),
            dimensions: kr_protocol::session::Dimensions::new(120, 40),
            attachment_count: kr_protocol::scalars::U64::new(1),
            application_state: kr_protocol::scalars::Nullable::null(),
            root_process: kr_protocol::scalars::Nullable::null(),
            closure: kr_protocol::scalars::Nullable::null(),
            environment_sources: None,
            root: None,
            application: None,
        }
    }

    /// A terminal attachment of the kind the session's worker reports.
    fn attachment(
        byte: u8,
        mode: AttachMode,
        presentation: Option<TerminalPresentationMode>,
        reason: Option<kr_protocol::attachment::PresentationReason>,
    ) -> AttachmentSummary {
        AttachmentSummary {
            attachment_id: kr_protocol::ids::AttachmentId::new(
                kr_protocol::scalars::Uuid::from_bytes([byte; 16]),
            ),
            ordinal: kr_protocol::ids::AttachmentOrdinal::new(u64::from(byte)),
            mode,
            claim_geometry: false,
            dimensions: kr_protocol::scalars::Nullable::some(
                kr_protocol::session::Dimensions::new(100, 30),
            ),
            presentation: kr_protocol::scalars::Nullable(presentation),
            presentation_reason: reason,
            terminal_profile_id: kr_protocol::scalars::Nullable::some("xterm-256color".to_owned()),
            granted: kr_protocol::scalars::CanonicalSet::new(),
            attached_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        }
    }

    /// KR-REQ-08.02: each terminal attachment is reported with its presentation and the reason for
    /// it, a direct one with none, one whose worker gave no reason as such, and an attachment that
    /// is not a terminal not at all.
    #[test]
    fn each_terminal_attachment_is_reported_with_its_presentation_and_reason() {
        use kr_protocol::attachment::PresentationReason;

        let attachments = [
            attachment(
                1,
                AttachMode::Terminal,
                Some(TerminalPresentationMode::Direct),
                None,
            ),
            attachment(
                2,
                AttachMode::Terminal,
                Some(TerminalPresentationMode::Viewport),
                Some(PresentationReason::SizeMismatch),
            ),
            attachment(
                3,
                AttachMode::Terminal,
                Some(TerminalPresentationMode::Viewport),
                None,
            ),
            attachment(4, AttachMode::Semantic, None, None),
        ];
        let entries = terminal_attachments(&attachments)
            .iter()
            .map(Document::json)
            .collect::<Vec<_>>();
        assert_eq!(
            entries.len(),
            3,
            "the semantic attachment is not a terminal"
        );
        assert_eq!(entries[0]["presentation"], "direct");
        assert_eq!(entries[0]["presentation_reason"], Value::Null);
        assert_eq!(entries[1]["presentation"], "viewport");
        assert_eq!(entries[1]["presentation_reason"], "size_mismatch");
        assert_eq!(
            entries[1]["dimensions"],
            json!({ "columns": 100, "rows": 30 })
        );
        assert_eq!(entries[1]["terminal_profile_id"], "xterm-256color");
        assert_eq!(entries[2]["presentation_reason"], Value::Null);

        let lines = terminal_attachment_lines(&attachments);
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0].as_str(),
            format!("attachment {}: direct", attachments[0].attachment_id)
        );
        assert_eq!(
            lines[1].as_str(),
            format!(
                "attachment {}: viewport (size_mismatch): its size is not the session's",
                attachments[1].attachment_id
            )
        );
        assert!(
            lines[2]
                .as_str()
                .ends_with("viewport, with no reason reported by this session's worker")
        );
    }

    #[test]
    fn a_closure_is_rendered_whole() {
        let record = ClosureRecord {
            session_id: kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes(
                [2; 16],
            )),
            session_epoch: kr_protocol::ids::SessionEpoch::V1,
            reason: kr_protocol::session::ClosureReason::CloseRequested,
            root_exit_code: kr_protocol::scalars::Nullable::some(kr_protocol::scalars::U64::new(
                143,
            )),
            root_signal: kr_protocol::scalars::Nullable::some("SIGTERM".to_owned()),
            terminated: vec![kr_protocol::session::TerminatedProcess {
                identity: kr_protocol::identity::ProcessStartIdentity::new(
                    42,
                    kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                    7,
                ),
                name: kr_protocol::scalars::Nullable::some("sh".to_owned()),
                forced: true,
            }],
            surviving: vec![
                kr_protocol::session::SurvivingResource {
                    kind: "process".to_owned(),
                    detail: "a window the broker opened".to_owned(),
                },
                kr_protocol::session::SurvivingResource {
                    kind: "desktop_resource".to_owned(),
                    detail: String::new(),
                },
                kr_protocol::session::SurvivingResource {
                    kind: "external".to_owned(),
                    detail: "a browser (process 9, started 3) was started outside the session"
                        .to_owned(),
                },
            ],
            ownership_coverage: kr_protocol::session::OwnershipCoverage::Incomplete,
            durability: kr_protocol::session::Durability::Volatile,
            closed_at_ms: kr_protocol::scalars::TimestampMs::new(9),
        };
        let rendered = closure(&record).json();
        assert_eq!(rendered["session_id"], json!(record.session_id.to_string()));
        assert_eq!(rendered["session_epoch"], json!("1"), "{rendered}");
        assert_eq!(rendered["terminated"][0]["pid"], json!(42));
        assert_eq!(
            rendered["terminated"][0]["start"],
            json!({ "pid": "42", "source": "linux_proc_stat", "start_value": "7" }),
            "{rendered}"
        );
        assert_eq!(rendered["terminated"][0]["name"], json!("sh"));
        assert_eq!(rendered["terminated"][0]["forced"], json!(true));
        // A kind this host and its workers write is said as it is, any other replaced; a detail is
        // the host's sentence, said as its class and length.
        assert_eq!(
            rendered["surviving"],
            json!([
                { "kind": "process", "detail": "[message withheld, 26 bytes]" },
                { "kind": "[a resource kind]", "detail": "[message withheld, 0 bytes]" },
                { "kind": "external", "detail": "[message withheld, 64 bytes]" },
            ])
        );
        assert_eq!(rendered["reason"], json!("close_requested"));
        assert_eq!(rendered["exit_code"], json!(143));
        assert_eq!(rendered["signal"], json!("SIGTERM"));
        assert_eq!(rendered["ownership_coverage"], json!("incomplete"));
        assert_eq!(rendered["durability"], json!("volatile"));
        assert_eq!(rendered["closed_at_ms"], json!(9));
        let mut fields: Vec<&str> = rendered
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "closed_at_ms",
                "durability",
                "exit_code",
                "ownership_coverage",
                "reason",
                "session_epoch",
                "session_id",
                "signal",
                "surviving",
                "terminated",
            ],
            "every field is checked above"
        );
    }

    /// A closure that counts entries it does not list is exported by what it lists and by one line
    /// that says how many it counts: the entry that carries the count is not rendered as a resource,
    /// and a closure that counts nothing has no such line.
    #[test]
    fn a_closure_that_counts_what_it_does_not_list_is_exported_with_its_two_numbers() {
        let closure_of = |surviving: Vec<kr_protocol::session::SurvivingResource>| ClosureRecord {
            session_id: kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes(
                [3; 16],
            )),
            session_epoch: kr_protocol::ids::SessionEpoch::V1,
            reason: kr_protocol::session::ClosureReason::WorkerCrash,
            root_exit_code: kr_protocol::scalars::Nullable::null(),
            root_signal: kr_protocol::scalars::Nullable::null(),
            terminated: Vec::new(),
            surviving,
            ownership_coverage: kr_protocol::session::OwnershipCoverage::Incomplete,
            durability: kr_protocol::session::Durability::Durable,
            closed_at_ms: kr_protocol::scalars::TimestampMs::new(9),
        };
        let listed = kr_protocol::session::SurvivingResource {
            kind: "process".to_owned(),
            detail: "process 42 is still running".to_owned(),
        };
        let counting = kr_protocol::session::ClosureOmission {
            ended: 4_000,
            other: 1,
            reason: kr_protocol::session::OmissionReason::Budget,
        };

        let rendered = closure(&closure_of(vec![listed.clone(), counting.entry()])).json();
        assert_eq!(
            rendered["surviving"],
            json!([{ "kind": "process", "detail": "[message withheld, 27 bytes]" }]),
            "{rendered}"
        );
        assert_eq!(
            rendered["not_listed"],
            json!(
                "closure entries listed: 1; not listed: 4000 of the ended processes and 1 of the \
                 other entries"
            ),
            "{rendered}"
        );

        let whole = closure(&closure_of(vec![listed])).json();
        assert!(whole.get("not_listed").is_none(), "{whole}");
    }

    #[test]
    fn the_shell_mode_is_reported_rather_than_assumed() {
        let summary = summary_for_tests();
        assert_eq!(
            session(&summary).json()["shell_mode"],
            json!("native_compat")
        );
        assert_eq!(
            session_line(&summary).text(),
            "   3  live     native_compat   120x40   1 attachment  -               /bin/zsh"
        );
    }

    /// KR-REQ-13.10: the application a session's line names is written out where a terminal would
    /// act on it or hide it, so a program's name cannot turn the shell path after it round; the
    /// document a script reads keeps the name as the worker reported it.
    #[test]
    fn the_application_in_a_line_is_written_out_where_a_terminal_would_hide_it() {
        let mut summary = summary_for_tests();
        summary.application = Some("claude\u{202e}gnp".to_owned());
        let line = session_line(&summary);
        assert!(
            line.text().contains("claude\\u{202e}gnp"),
            "the line writes the override out: {}",
            line.text()
        );
        assert!(!line.text().contains('\u{202e}'), "{}", line.text());
        assert_eq!(
            session(&summary).json()["application"],
            json!("claude\u{202e}gnp")
        );
    }

    /// KR-REQ-23.25: text planted in every leaf of a session, its closure and its size that can
    /// hold free text reaches the session's document and its lines only as content the person
    /// asked for: the shell, the directory, the desktop and a terminated process's name. A
    /// surviving resource's detail is said as its class and length, and a kind this host does not
    /// write, and a signal no platform names, as their placeholders.
    #[test]
    fn planted_text_in_a_session_shows_only_where_it_was_asked_for() {
        let mut shown = std::collections::BTreeSet::new();
        for summary in planted::<SessionSummary>() {
            shown.extend(only_asked("kr status", &session(&summary)));
            only_asked_lines(
                "kr status",
                &[session_line(&summary), desktop_line(&summary)],
            );
            if let Some(record) = summary.closure.as_ref() {
                let rendered = closure(record).json();
                let withheld = format!("[message withheld, {} bytes]", planted_text().len());
                assert_eq!(rendered["surviving"][0]["detail"], json!(withheld));
                assert_eq!(rendered["surviving"][0]["kind"], json!("[a resource kind]"));
                assert_eq!(
                    rendered["signal"],
                    json!("[a signal name this build does not list]")
                );
            }
        }
        for asked in ["shell", "cwd", "application", "closure.terminated[].name"] {
            assert!(
                shown.contains(asked),
                "{asked} shows what the session holds"
            );
        }
    }

    /// KR-REQ-23.25: text planted in every leaf of a launch surface reaches its document and its
    /// line only as content the person asked for: an offer's package, label and command.
    #[test]
    fn planted_text_in_a_launch_surface_shows_only_where_it_was_asked_for() {
        let mut shown = std::collections::BTreeSet::new();
        for surface in planted::<ShellLaunchSurfaceResult>() {
            shown.extend(only_asked("kr status", &launch_surface(&surface)));
            only_asked_lines("kr status", &[launch_surface_line(&surface)]);
        }
        for asked in [
            "offers[].plugin_id",
            "offers[].label",
            "offers[].command.arguments[]",
            "offers[].command.quoted_command",
        ] {
            assert!(
                shown.contains(asked),
                "{asked} shows what the surface holds: {shown:?}"
            );
        }
    }

    /// A record of a check as a worker reports one, with the answer, the source, the time and the
    /// words a case gives it.
    fn finding(
        capability: &str,
        state: CapabilityState,
        source: CapabilityEvidenceSource,
        observed_at_ms: u64,
        words: Sentence,
    ) -> CapabilityRecord {
        let mut record = planted::<DesktopCapabilityReport>()
            .remove(0)
            .records
            .remove(0);
        record.capability = CapabilityId::new(capability).expect("a capability");
        record.state = state;
        record.evidence_source = source;
        record.observed_at_ms = TimestampMs::new(observed_at_ms);
        record.disabled_reason = Nullable::some(words);
        record
    }

    /// A report of a desktop that has a login session, with the records a case gives it.
    fn report_of(records: Vec<CapabilityRecord>) -> DesktopCapabilityReport {
        let mut report = planted::<DesktopCapabilityReport>().remove(0);
        report.desktop.desktop_session_id = Nullable::some(
            DesktopSessionId::new(
                "macos_security_session:uid=501:session=100019:generation=7:boot=ab",
            )
            .expect("a name"),
        );
        report.records = records;
        report
    }

    /// This machine's clock, in milliseconds since the epoch.
    fn now_ms() -> u64 {
        u64::try_from(jiff::Timestamp::now().as_millisecond()).expect("after the epoch")
    }

    /// Whether `text` is a time as a reader's clock says it: `14:02`, or `26 Nov 14:02`.
    fn reads_as_a_time(text: &str) -> bool {
        let clock = |part: &str| {
            part.len() == 5
                && part.bytes().enumerate().all(|(place, byte)| {
                    if place == 2 {
                        byte == b':'
                    } else {
                        byte.is_ascii_digit()
                    }
                })
        };
        match text.split(' ').collect::<Vec<_>>().as_slice() {
            [time] => clock(time),
            [day, month, time] => {
                day.parse::<u8>().is_ok()
                    && month.len() == 3
                    && month.chars().all(|letter| letter.is_ascii_alphabetic())
                    && clock(time)
            }
            _ => false,
        }
    }

    /// KR-REQ-11.17: a finding of a disclosed check says that it passed or that it failed, and when
    /// its own check ended, in the place the state word was. A record that no check made, a
    /// platform's answer and a signed record, keeps its state word and no time: nothing was run
    /// for it, and a platform answer is made again at each read.
    #[test]
    fn a_finding_says_when_its_check_passed_or_failed_and_every_other_record_keeps_its_state() {
        let ended = now_ms() - 3 * 60 * 60 * 1000;
        for state in [
            CapabilityState::QualifiedAvailable,
            CapabilityState::MissingInstallation,
            CapabilityState::PermissionRequired,
            CapabilityState::Incompatible,
            CapabilityState::TemporarilyUnavailable,
            CapabilityState::NotTested,
        ] {
            for source in [
                CapabilityEvidenceSource::DisclosedProbe,
                CapabilityEvidenceSource::PlatformQuery,
                CapabilityEvidenceSource::SignedCompatibilityRecord,
                CapabilityEvidenceSource::NotProbed,
            ] {
                let report = report_of(vec![finding(
                    capabilities::SCREEN_CAPTURE,
                    state,
                    source,
                    ended,
                    Sentence::new().stated("the words of the check"),
                )]);
                let lines = capability_lines(&report);
                assert_eq!(lines.len(), 1, "a report of one record has one line");
                let column = match (source, state) {
                    (
                        CapabilityEvidenceSource::DisclosedProbe,
                        CapabilityState::QualifiedAvailable,
                    ) => {
                        format!("passed at {}", local_moment(ended))
                    }
                    (
                        CapabilityEvidenceSource::DisclosedProbe,
                        CapabilityState::PermissionRequired
                        | CapabilityState::TemporarilyUnavailable
                        | CapabilityState::Incompatible,
                    ) => format!("failed at {}:", local_moment(ended)),
                    _ => state.as_str().to_owned(),
                };
                assert_eq!(
                    lines[0].text(),
                    format!(
                        "  {:<26} {:<24} the words of the check",
                        capabilities::SCREEN_CAPTURE,
                        column
                    ),
                    "{state:?} from {source:?}"
                );
            }
        }
        // The time is the reader's own clock, with the day first when it is not today's.
        let recent = local_moment(ended).to_string();
        assert!(reads_as_a_time(&recent), "{recent}");
        let old = local_moment(now_ms() - 72 * 60 * 60 * 1000).to_string();
        assert!(reads_as_a_time(&old), "{old}");
        assert_eq!(
            old.split(' ').count(),
            3,
            "a day that is not today's is said: {old}"
        );
    }

    /// KR-REQ-11.17: the words a check gave follow its time unchanged, so the command that looks
    /// for the read check's own words still finds the path as its class and its length.
    #[test]
    fn a_finding_keeps_the_words_of_its_check_after_its_time() {
        let path = "/tmp/named.txt";
        let report = report_of(vec![finding(
            capabilities::AUTHORISED_FILE_READ,
            CapabilityState::QualifiedAvailable,
            CapabilityEvidenceSource::DisclosedProbe,
            now_ms(),
            Sentence::new()
                .stated("it read ")
                .path(std::path::Path::new(path)),
        )]);
        let lines = capability_lines(&report);
        let withheld = crate::shown::withheld(ContentClass::Path, path);
        assert!(
            withheld.as_str().starts_with("[path withheld, "),
            "{withheld}"
        );
        assert!(
            lines[0].text().contains("passed at ")
                && lines[0].text().ends_with(&format!("it read {withheld}")),
            "{:?}",
            lines[0].text()
        );
    }

    /// KR-REQ-11.17: the summary of a desktop does not say its capabilities are established; it says
    /// how many are ready or passed, for one capability as for six. A platform's own yes counts as
    /// it always did, under the word ready, and so does a check's result, under the word passed.
    #[test]
    fn the_summary_counts_capabilities_ready_or_passed_and_establishes_nothing() {
        let ended = now_ms();
        let words = || Sentence::new().stated("the words of the check");
        let record =
            |capability: &str, state, source| finding(capability, state, source, ended, words());
        let one = report_of(vec![record(
            capabilities::SCREEN_CAPTURE,
            CapabilityState::QualifiedAvailable,
            CapabilityEvidenceSource::DisclosedProbe,
        )]);
        let none = report_of(vec![record(
            capabilities::SCREEN_CAPTURE,
            CapabilityState::NotTested,
            CapabilityEvidenceSource::NotProbed,
        )]);
        let six = report_of(vec![
            record(
                capabilities::SCREEN_CAPTURE,
                CapabilityState::QualifiedAvailable,
                CapabilityEvidenceSource::DisclosedProbe,
            ),
            record(
                capabilities::INPUT_INJECTION,
                CapabilityState::PermissionRequired,
                CapabilityEvidenceSource::DisclosedProbe,
            ),
            record(
                capabilities::ACCESSIBILITY,
                CapabilityState::NotTested,
                CapabilityEvidenceSource::NotProbed,
            ),
            record(
                capabilities::APPLICATION_LAUNCH,
                CapabilityState::QualifiedAvailable,
                CapabilityEvidenceSource::DisclosedProbe,
            ),
            record(
                capabilities::DISPLAY_SERVER,
                CapabilityState::QualifiedAvailable,
                CapabilityEvidenceSource::PlatformQuery,
            ),
            record(
                capabilities::AUTHORISED_FILE_READ,
                CapabilityState::TemporarilyUnavailable,
                CapabilityEvidenceSource::DisclosedProbe,
            ),
        ]);
        for (report, passing, all) in [(one, 1, 1), (none, 0, 1), (six, 3, 6)] {
            let line = desktop_summary_line(&report);
            assert_eq!(
                line.text(),
                format!(
                    "desktop macos_security_session:uid=501:session=100019:generation=7:boot=ab \
                     ({}, {}; capabilities ready or passed: {passing} of {all})",
                    report.desktop.display_server.as_str(),
                    report.desktop.availability.as_str()
                )
            );
            assert!(!line.text().contains("established"), "{:?}", line.text());
        }
    }

    /// KR-REQ-11.17: the checks line says where the checks stand and when, for each state they can
    /// be in, and a run whose time the host did not give says so.
    #[test]
    fn the_checks_line_says_where_the_checks_stand_and_when_for_each_state() {
        let started = now_ms() - 2 * 60 * 60 * 1000;
        let finished = started + 90_000;
        let moment = |milliseconds: u64| local_moment(milliseconds).to_string();
        let said = |state, began: Option<u64>, ended: Option<u64>, failure| {
            checks_line(&CapabilityChecks {
                state,
                started_at_ms: Nullable(began.map(TimestampMs::new)),
                finished_at_ms: Nullable(ended.map(TimestampMs::new)),
                session_id: Nullable::null(),
                failure: Nullable(failure),
            })
            .text()
            .to_owned()
        };
        assert_eq!(
            said(CapabilityChecksState::NotRun, None, None, None),
            "desktop checks: not run since this host started. Run `kr host desktop-checks`."
        );
        assert_eq!(
            said(CapabilityChecksState::Running, Some(started), None, None),
            format!("desktop checks: running since {}.", moment(started))
        );
        assert_eq!(
            said(
                CapabilityChecksState::Current,
                Some(started),
                Some(finished),
                None
            ),
            format!("desktop checks: ran at {}.", moment(finished))
        );
        assert_eq!(
            said(CapabilityChecksState::Current, Some(started), None, None),
            format!("desktop checks: ran at {}.", moment(started)),
            "a run whose end is not recorded says when it began"
        );
        assert_eq!(
            said(
                CapabilityChecksState::Stale,
                Some(started),
                Some(finished),
                None
            ),
            format!(
                "desktop checks: ran at {}. Since then something they ran against changed (a \
                 login, a session, an update or a tool), so their findings are withdrawn. Run \
                 `kr host desktop-checks` again.",
                moment(finished)
            )
        );
        for failure in [
            None,
            Some(CapabilityChecksFailure::NoSession),
            Some(CapabilityChecksFailure::WorkerRefused),
            Some(CapabilityChecksFailure::WorkerUnreachable),
            Some(CapabilityChecksFailure::WorkerFailed),
        ] {
            assert_eq!(
                said(
                    CapabilityChecksState::Failed,
                    Some(started),
                    Some(finished),
                    failure
                ),
                format!(
                    "desktop checks: failed at {}. {}",
                    moment(finished),
                    crate::desktop_checks::failure_words(failure.as_ref()).as_str()
                ),
                "{failure:?}"
            );
        }
        assert_eq!(
            said(CapabilityChecksState::Current, None, None, None),
            "desktop checks: ran at an unknown time."
        );
    }

    /// KR-REQ-23.25: the host's power, its build and its desktop show planted text only where the
    /// person asked for it (the desktop's identifier, its account and a capability's binary) and
    /// where the host's own export text is said through its door (what a logout does to each
    /// profile, and a capability's identity and reason). The assertion's name, why none is held,
    /// the platform's session name and the compositor's are the host's text, said as their class
    /// and length.
    #[test]
    fn planted_text_in_the_host_shows_only_where_it_was_asked_for() {
        for info in planted::<HostInfoResult>() {
            only_asked("kr doctor", &host(&info));
            assert!(!power_line(&info.power).as_str().contains(MARKER));
        }
        for state in planted::<SleepInhibitionState>() {
            let rendered = only_asked("kr host power", &power(&state));
            assert!(rendered.is_empty(), "{rendered:?}");
            let json = power(&state).json();
            assert_eq!(
                json["holder"],
                json!(format!("[name withheld, {} bytes]", planted_text().len()))
            );
        }
        let mut shown = std::collections::BTreeSet::new();
        for result in planted::<EnvironmentCapabilitiesResult>() {
            shown.extend(only_asked_or_host_text(
                "kr doctor",
                &environment_capabilities(&result),
                &[
                    "persistence[].mechanism",
                    "persistence[].detail",
                    "desktop.capabilities[].facility_identity",
                    "desktop.capabilities[].disabled_reason",
                ],
            ));
            only_asked_lines(
                "kr doctor",
                &[
                    desktop_summary_line(&result.desktop),
                    checks_line(&result.checks),
                ],
            );
            // A capability's line says its reason through the door, and nothing else it holds
            // shows unasked.
            for (line, record) in capability_lines(&result.desktop)
                .iter()
                .zip(&result.desktop.records)
            {
                let door = record
                    .disabled_reason
                    .as_ref()
                    .map_or(0, |reason| reason.as_str().matches(MARKER).count());
                assert_eq!(line.unasked(MARKER), door, "{:?}", line.text());
            }
            for (line, entry) in persistence_lines(&result.persistence)
                .iter()
                .zip(&result.persistence)
            {
                assert_eq!(
                    line.as_str(),
                    format!(
                        "a {} session at logout: {} ({})",
                        entry.profile.as_str(),
                        entry.persistence.as_str(),
                        entry.mechanism().as_str()
                    )
                );
            }
        }
        for asked in [
            "desktop.desktop.os_user",
            "desktop.capabilities[].binary",
            "desktop.capabilities[].facility_identity",
            "desktop.capabilities[].disabled_reason",
        ] {
            assert!(shown.contains(asked), "{asked} shows what was asked for");
        }
    }
}
