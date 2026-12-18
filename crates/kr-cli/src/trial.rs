//! The trial session: one session of the person's own shell, made and closed before a terminal
//! profile is made a program's default.
//!
//! A window opened through a default profile is a session, so a person whose shell cannot start
//! one would find every new window a plain shell with a line that says why. The trial finds that
//! out first, by running this installation's own `kr new --invisible --json` as a child, as a person
//! would, and then closes the session it made. It starts nothing but those two commands, and ends
//! each at its bound.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use kr_shell_integration::host::terminal_profile::defaults::Trial;

/// How long the create of the trial session may take. The daemon waits 75 seconds for a shell that
/// does not qualify, so a create that is going to be refused is refused within this.
pub const CREATE_BOUND: Duration = Duration::from_secs(90);

/// How long the close of the trial session may take. A session at a prompt closes at once.
pub const CLOSE_BOUND: Duration = Duration::from_secs(20);

/// How much of a command's answer is kept. The document of one session is a few hundred bytes.
const ANSWER_LIMIT: usize = 64 * 1024;

/// How often a running child is looked at.
const LOOK: Duration = Duration::from_millis(25);

/// How long a child that was ended at its bound is looked at for its end, which the bound does not
/// count.
const AFTER_THE_END: Duration = Duration::from_secs(1);

/// Makes the trial session with the `kr` at `program` and closes it again.
///
/// The shell qualified where the create answered with a session: the close is not part of the
/// answer, and a session that could not be closed is one idle session that `kr close --idle`
/// closes. A create that failed, that answered no session, or that did not end within
/// [`CREATE_BOUND`] is a trial that failed.
#[must_use]
pub fn run(program: &Path) -> Trial {
    run_within(program, CREATE_BOUND, CLOSE_BOUND)
}

/// [`run`] with the bounds of the two commands given.
#[must_use]
pub fn run_within(program: &Path, create_bound: Duration, close_bound: Duration) -> Trial {
    let Some(answer) = call(program, &["new", "--invisible", "--json"], create_bound) else {
        return Trial::Failed;
    };
    let Some(session) = session_of(&answer) else {
        return Trial::Failed;
    };
    // The identifier is text that a program printed: it follows `--`, so that nothing it says is
    // read as an option.
    let _ = call(program, &["close", "--", &session], close_bound);
    Trial::Qualified
}

/// The `new` answer: the session it made. Whatever else the answer holds is not read.
#[derive(Deserialize)]
struct NewDocument {
    session_id: String,
}

/// The identifier of the session that `kr new --json` printed, where it printed one.
fn session_of(answer: &[u8]) -> Option<String> {
    let document = serde_json::from_slice::<NewDocument>(answer).ok()?;
    (!document.session_id.is_empty()).then_some(document.session_id)
}

/// Runs `program` with `arguments`, reading nothing from the person and showing nothing to them,
/// and ends it at `bound`. What it printed on standard output is the answer where it ended on its
/// own with success and the whole of it was read.
fn call(program: &Path, arguments: &[&str], bound: Duration) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let reader = child
        .stdout
        .take()
        .and_then(|pipe| crate::child_output::collect(pipe, ANSWER_LIMIT, "trial answer").ok());
    let deadline = Instant::now() + bound;
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(LOOK.min(deadline.saturating_duration_since(Instant::now())));
            }
            Ok(None) | Err(_) => {
                // This process's own child, not collected yet: it is ended by its own handle and
                // looked at for a short time, never waited for without an end.
                let _ = child.kill();
                let until = Instant::now() + AFTER_THE_END;
                while child.try_wait().is_ok_and(|status| status.is_none())
                    && Instant::now() < until
                {
                    std::thread::sleep(LOOK);
                }
                break None;
            }
        }
    };
    // A child that was ended at its bound leaves nothing to wait for: a program it started may hold
    // the pipe open, and what is in it is the front of an answer at best.
    let answer = reader?.finish(if ended.is_some() {
        crate::child_output::GRACE
    } else {
        Duration::ZERO
    });
    (ended?.success() && answer.complete).then_some(answer.bytes)
}
