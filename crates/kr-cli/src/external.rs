//! `kr external start`: a program that outlives the session.
//!
//! A browser or a simulator that a person wants to keep after a session ends is not one of the
//! session's processes, so closing the session does not end it. This command asks the session's
//! worker, which starts it outside the session's job and records it as an external resource: the
//! session's closure lists it for as long as it runs.
//!
//! The command runs outside every KalaReach session and refuses to run inside one. The worker
//! asks the operating system who the caller is and refuses a caller inside the session whatever
//! this command says, so the guard here stops an accident and the worker's check stops the rest.
//! A process of this account that is not in a session can still ask another session's worker
//! directly, as it can end that session's processes with the platform's own tools.

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;
use kr_protocol::ids::EnvironmentId;
use kr_protocol::method::Method;
use kr_protocol::session_external::{SessionExternalStartParams, SessionExternalStartResult};

use crate::cli::{ExternalCommand, ExternalStartArguments};
use crate::error::{CliError, Result};
use crate::output::{self, Document};
use crate::report::Completion;
use crate::resolve::SessionSelector;
use crate::stdout_line;

/// Why this command stays outside a session, in the words of its refusal.
const WHY: &str = "a program that outlives a session is started by the person at this machine, \
                   outside every session, since a command inside one could start a replacement for \
                   itself that the session's job does not hold";

/// Runs one `kr external` command and prints its result.
///
/// # Errors
///
/// Returns the guard's refusal inside a session, a usage mistake, the worker's refusal, or a
/// transport failure.
pub async fn run(paths: &HostPaths, command: ExternalCommand, json: bool) -> Result<Completion> {
    match command {
        ExternalCommand::Start(arguments) => start(paths, arguments, json)
            .await
            .map(|()| Completion::Done),
    }
}

/// `kr external start`.
async fn start(paths: &HostPaths, arguments: ExternalStartArguments, json: bool) -> Result<()> {
    crate::bind::require_outside(&crate::build_id(), WHY).await?;
    let mut words = arguments.command.into_iter();
    let program = words
        .next()
        .ok_or_else(|| CliError::Usage(Shown::said("a program is needed after --")))?;
    let selector = SessionSelector::parse(&arguments.session)?;
    let wanted = arguments
        .selector
        .environment
        .as_deref()
        .map(|text| {
            text.parse::<EnvironmentId>().map_err(|_| {
                CliError::Usage(Shown::said(
                    "the text given is not an environment identifier",
                ))
            })
        })
        .transpose()?;
    let (known, descriptor) = crate::resolve::find(paths, &selector, wanted)?;
    let mut worker = crate::resolve::open_worker(&descriptor, crate::build_id()).await?;
    let target = crate::attach::target(&descriptor);
    let params = SessionExternalStartParams {
        session_id: descriptor.session_id,
        program,
        arguments: words.collect(),
    };
    let unknown = crate::unknown::Unknown {
        what: "the start",
        read_back: crate::unknown::ReadBack::of(
            shown!("{}", descriptor.session_id),
            arguments
                .selector
                .environment
                .as_ref()
                .map(|_| shown!("{}", known.environment_id)),
        ),
        later: None,
    };
    let started: SessionExternalStartResult = crate::unknown::mutate_naming(
        &mut worker,
        Method::SessionExternalStart,
        target,
        &params,
        None,
        &unknown,
    )
    .await?;
    if json {
        output::document(&started_document(&started));
    } else {
        output::lines(&[
            stdout_line!(
                "Started process {} (start {}) outside session {}.",
                output::said(&started.process.pid),
                output::said(&started.process.start_value),
                output::said(&started.session_id)
            ),
            stdout_line!(
                "Closing the session does not end it; end it with this system's own tools. The \
                 session's closure lists it while it runs."
            ),
        ]);
    }
    Ok(())
}

/// What a start answers, as a document: the process, by the identifier and start the person ends
/// it by.
fn started_document(started: &SessionExternalStartResult) -> Document {
    Document::new()
        .with("session_id", output::said(&started.session_id))
        .with(
            "start",
            Document::new()
                .with("pid", output::said(&started.process.pid))
                .with("source", crate::shown::wire_word(started.process.source))
                .with("start_value", output::said(&started.process.start_value)),
        )
}

#[cfg(test)]
mod tests {
    use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
    use kr_protocol::ids::SessionId;
    use kr_protocol::scalars::Uuid;
    use kr_protocol::session_external::SessionExternalStartResult;

    use super::started_document;

    /// KR-REQ-07.63: the document of a start names the process once, by the identifier and the start
    /// the person ends it by.
    #[test]
    fn the_document_of_a_start_names_the_process_once() {
        let started = SessionExternalStartResult {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            process: ProcessStartIdentity::new(
                4242,
                ProcessStartSource::WindowsProcessCreationTime,
                77,
            ),
            name: "tool.exe".to_owned(),
        };
        let document = started_document(&started).json();
        assert!(
            document.get("pid").is_none(),
            "the identifier is in the start member only: {document}"
        );
        assert_eq!(
            document["start"]["pid"], "4242",
            "the start member names the process: {document}"
        );
    }
}
