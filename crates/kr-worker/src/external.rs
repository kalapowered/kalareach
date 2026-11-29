//! Starting a program outside the session's job at the local owner's request.
//!
//! A browser or a simulator a person wants to keep after the session ends is not one of the
//! session's processes, so the closure never ends it. The owner asks the session's worker to start
//! it, the worker starts it in no job of its own, and the closure lists it for as long as it runs.
//!
//! * **Only the person at this machine asks.** The registry takes the local socket alone and the
//!   command refuses to run inside a session. This module is the worker's own check: the kernel is
//!   asked who the caller is, and a caller that is inside the session, or whose place the kernel
//!   would not establish, is refused. The caller's own word about what it is decides nothing.
//! * **Only where a job holds the session and a desktop is shared.** A worker that is not bound to
//!   the person's desktop refuses, as does a worker on a platform whose sessions no job holds.
//! * **It holds nothing of the session.** The program is created suspended, in no job of the
//!   worker's, with the null device for its standard streams, the only handles it inherits, and an
//!   environment that holds no variable the worker's own `KR_` names. The kernel is asked that the
//!   session's job does not hold it, and a record that says a program was started is written
//!   before it runs.

use kr_protocol::identity::WorkerProfile;
use kr_protocol::session_external::{
    MAX_EXTERNAL_ARGUMENT_BYTES, MAX_EXTERNAL_ARGUMENTS, MAX_EXTERNAL_PROGRAM_BYTES,
    SessionExternalStartParams,
};

use crate::error::{Result, WorkerError};
use crate::questions::binding::Binding;

/// Admits the caller of a start: one the kernel found outside the session, and nobody else.
///
/// `binding` is what the worker established about the process on the other end of the connection
/// before it read the request. A caller inside the session could otherwise start a replacement for
/// itself that the session's job does not hold, which is the escape the job exists to prevent.
///
/// # Errors
///
/// Returns `PERMISSION_DENIED` for a caller inside the session, for one whose place the kernel did
/// not establish, and for a request that was never bound.
pub fn admit_caller(binding: Option<&Binding>) -> Result<()> {
    match binding {
        Some(Binding::Unbound(_)) => Ok(()),
        Some(Binding::Verified(_)) => Err(WorkerError::PermissionDenied {
            detail: "this request comes from inside the session, and only the person at this \
                     machine, outside it, starts a program that outlives the session"
                .to_owned(),
        }),
        Some(Binding::Undetermined(why)) => Err(WorkerError::PermissionDenied {
            detail: format!(
                "whether this request comes from inside the session could not be established \
                 ({why}), so no program is started"
            ),
        }),
        None => Err(WorkerError::PermissionDenied {
            detail: "this request was not bound to the session before it was read".to_owned(),
        }),
    }
}

/// Admits the request: what was asked is within the bounds, and this worker can start the program
/// where it runs.
///
/// What was asked is read first, so a request that is malformed is refused alike on every platform.
///
/// # Errors
///
/// Returns `INVALID_ARGUMENT` for a program that is not an absolute path or an argument over its
/// bound, and `UNSUPPORTED_CAPABILITY` where the worker cannot hold the program outside a job.
pub fn admit_request(params: &SessionExternalStartParams, profile: WorkerProfile) -> Result<()> {
    if params.program.len() > MAX_EXTERNAL_PROGRAM_BYTES
        || !std::path::Path::new(&params.program).is_absolute()
    {
        return Err(WorkerError::InvalidArgument(format!(
            "the program is an absolute path of at most {MAX_EXTERNAL_PROGRAM_BYTES} bytes"
        )));
    }
    if params.arguments.len() > MAX_EXTERNAL_ARGUMENTS
        || params
            .arguments
            .iter()
            .any(|argument| argument.len() > MAX_EXTERNAL_ARGUMENT_BYTES)
    {
        return Err(WorkerError::InvalidArgument(format!(
            "at most {MAX_EXTERNAL_ARGUMENTS} arguments of at most {MAX_EXTERNAL_ARGUMENT_BYTES} \
             bytes each"
        )));
    }
    if !cfg!(windows) {
        return Err(WorkerError::Unsupported {
            detail: "a program is started outside a session's job only by a worker on Windows, \
                     where a job holds the session"
                .to_owned(),
        });
    }
    if profile != WorkerProfile::DesktopBound {
        return Err(WorkerError::Unsupported {
            detail: "this worker is not bound to the person's desktop, so a program it started \
                     would run on a desktop nobody sees"
                .to_owned(),
        });
    }
    Ok(())
}

/// Refuses a program that is not one the operating system starts itself.
///
/// Only `.exe` and `.com` are programs. A batch file is run by `cmd.exe`, a script by its
/// interpreter, and a program a runtime runs by that runtime: the process that starts is the
/// interpreter or the runtime, and its identity is not the program's.
///
/// # Errors
///
/// Returns the reason by its kind of file, in a fixed text. The program's path and its extension
/// are the caller's words and the refusal is shown to the person, so it holds no part of them.
pub fn refuse_program(program: &std::path::Path) -> std::result::Result<(), &'static str> {
    let extension = program
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("exe" | "com") => Ok(()),
        Some("cmd" | "bat") => Err("the program is a batch file, which cmd.exe runs, and the \
                                    process that would start is cmd.exe, not the program"),
        Some("ps1") => Err(
            "the program is a PowerShell script, which an interpreter runs, and \
                            the process that would start is the interpreter, not the program",
        ),
        Some("js" | "mjs" | "cjs" | "vbs" | "wsf" | "py") => Err("the program is a script, \
                            which a runtime runs, and the process that would start is the \
                            runtime, not the program"),
        Some(_) => Err(
            "the program is not a .exe or a .com file, and only a .exe or a .com \
                        program is started here",
        ),
        None => Err(
            "the program has no extension, and only a .exe or a .com program is \
                     started here",
        ),
    }
}

/// The base name of the program's executable, which is all the record keeps of it, within the
/// bound the protocol states for the name the start answers.
#[must_use]
pub fn base_name(program: &str) -> String {
    crate::ownership::external_name(
        &std::path::Path::new(program)
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
    )
}

/// Starts the program outside the session's job and records it, and answers who it is.
///
/// # Errors
///
/// Returns why nothing was started: the program is not one the platform starts (an extension that
/// is not `.exe` or `.com`, or a command line over the platform's bound: `INVALID_ARGUMENT`, and
/// no line is written), the session is closing, the record could not be written, the room is used,
/// or the program could not be created or was held by the session's job. Where no job holds a
/// session the request is refused before it gets here, and refused again here.
#[cfg(windows)]
pub fn start(
    session: &mut crate::session::Session,
    params: &SessionExternalStartParams,
) -> Result<kr_protocol::session_external::SessionExternalStartResult> {
    use std::os::windows::ffi::OsStrExt as _;

    use crate::windows::launch::{Environment, OutsideSpec, Variable, start_outside};

    let root = session
        .root_identity()
        .ok_or_else(|| WorkerError::ResourceUnavailable {
            detail: "this session's root shell is not running, so no job holds it".to_owned(),
        })?;
    let job = crate::windows::job::holding(u32::try_from(root.pid.get()).unwrap_or_default())
        .ok_or_else(|| WorkerError::ResourceUnavailable {
            detail: "the session's job is not held by this worker".to_owned(),
        })?;
    let program = std::path::Path::new(&params.program);
    // What the platform would refuse about the program is refused before anything is written: a
    // program that is not started leaves no line in the record.
    refuse_program(program).map_err(|why| WorkerError::InvalidArgument(why.to_owned()))?;
    crate::windows::launch::command_line(program, &params.arguments)
        .map_err(WorkerError::InvalidArgument)?;
    let directory = program
        .parent()
        .ok_or_else(|| WorkerError::InvalidArgument("the program has no folder".to_owned()))?;
    let variables: Vec<Variable> = std::env::vars_os()
        .filter(|(name, _)| {
            !name
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("KR_")
        })
        .map(|(name, value)| (name.encode_wide().collect(), value.encode_wide().collect()))
        .collect();
    let environment =
        Environment::from_variables(variables).map_err(WorkerError::InvalidArgument)?;

    // The record that says a program was started is on disk before the program runs.
    session.begin_external()?;
    let name = base_name(&params.program);
    let mut identity = None;
    let outside = start_outside(
        &OutsideSpec {
            program,
            arguments: &params.arguments,
            directory,
            environment: &environment,
            session: &job,
        },
        |outside| {
            let found = kr_ipc::identity::process_start_identity(outside.id())
                .map_err(|error| format!("its start could not be read: {error}"))?;
            session.add_external(found.clone(), &name);
            identity = Some(found);
            Ok(())
        },
    )
    .map_err(|error| WorkerError::ResourceUnavailable {
        detail: format!("the program was not started: {error}"),
    })?;
    drop(outside);
    let process = identity.ok_or_else(|| WorkerError::ResourceUnavailable {
        detail: "the program was started and its identity was not read".to_owned(),
    })?;
    Ok(kr_protocol::session_external::SessionExternalStartResult {
        session_id: params.session_id,
        process,
        name,
    })
}

/// Where no job holds a session, nothing is started.
///
/// # Errors
///
/// Always returns `UNSUPPORTED_CAPABILITY`.
#[cfg(not(windows))]
pub fn start(
    _session: &mut crate::session::Session,
    _params: &SessionExternalStartParams,
) -> Result<kr_protocol::session_external::SessionExternalStartResult> {
    Err(WorkerError::Unsupported {
        detail: "a program is started outside a session's job only by a worker on Windows, where \
                 a job holds the session"
            .to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::refuse_program;

    #[test]
    fn only_an_exe_or_a_com_is_a_program() {
        for accepted in [
            "C:\\bin\\agent.exe",
            "C:\\bin\\AGENT.EXE",
            "C:\\bin\\old.com",
        ] {
            assert_eq!(refuse_program(Path::new(accepted)), Ok(()), "{accepted}");
        }
        for (refused, named) in [
            ("C:\\npm\\codex.cmd", "batch file"),
            ("C:\\npm\\codex.BAT", "batch file"),
            ("C:\\npm\\codex.ps1", "PowerShell script"),
            ("C:\\npm\\codex.js", "runtime"),
            ("C:\\npm\\codex.mjs", "runtime"),
            ("C:\\bin\\agent.dll", "not a .exe or a .com file"),
            ("C:\\bin\\agent", "no extension"),
        ] {
            let why = refuse_program(Path::new(refused)).expect_err(refused);
            assert!(why.contains(named), "{refused}: {why}");
        }
    }

    /// The refusal reaches the person who asked and is shown to them, so it says what kind of file
    /// the program is and nothing the caller wrote: two programs of one kind are refused in the
    /// same words, whatever their paths and extensions are.
    #[test]
    fn a_refusal_carries_no_part_of_the_path_or_the_extension() {
        for (one, other) in [
            ("C:\\npm\\codex.cmd", "D:\\elsewhere\\other.BAT"),
            ("C:\\npm\\codex.ps1", "D:\\elsewhere\\other.PS1"),
            ("C:\\npm\\codex.js", "D:\\elsewhere\\other.py"),
            ("C:\\bin\\agent.dll", "D:\\elsewhere\\other.zzz"),
            ("C:\\bin\\agent", "D:\\elsewhere\\other"),
        ] {
            let first = refuse_program(Path::new(one)).expect_err(one);
            let second = refuse_program(Path::new(other)).expect_err(other);
            assert_eq!(first, second, "{one} and {other}");
        }
    }

    /// The caller chooses the path, so a path with terminal control characters, in its folders or
    /// in its extension, or one near the bound of the request, must not make a refusal that holds
    /// them or one over the bound of an error message.
    #[test]
    fn a_refusal_has_no_control_character_and_is_within_the_bound_of_an_error_message() {
        let long = format!("C:\\{}.bat", "a".repeat(4_000));
        let unknown = format!("C:\\agent.{}", "z".repeat(4_000));
        for path in [
            "C:\\bin\\\u{1b}[31mred\u{7}.bat",
            "C:\\bin\\agent.\u{1b}[2J",
            "C:\\bin\\\u{1b}]0;title\u{7}agent",
            long.as_str(),
            unknown.as_str(),
        ] {
            let why = refuse_program(Path::new(path)).expect_err("not a program");
            assert!(
                !why.chars().any(char::is_control),
                "a control character reaches the person in {why:?}"
            );
            assert!(
                why.len() <= kr_protocol::error::MAX_ERROR_MESSAGE_LEN,
                "the refusal is {} bytes, over the bound of an error message",
                why.len()
            );
        }
    }
}
