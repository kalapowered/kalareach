//! The opening of a run in a terminal: the list of what this run can do, and the one question.
//!
//! The list is fixed. It is chosen from the person's options and four facts of this computer, runs
//! no command and reads no state, so nothing that a step finds later can make it false. Each step
//! decides, when it runs, whether its work is done already or was turned off, and says so.

use kr_client::shown;
use kr_client::shown::Shown;

use super::course::Course;
use super::plan::Step;
use super::steps::{Host, Surface, tell_of_the_daily_read};

/// The line that heads the list.
const HEADING: &str = "Where it can, KalaReach setup will:";

/// The line under the list: what the steps do about work that is done already.
const SKIPS: &str = "It skips what is done already, and what was turned off.";

/// The line of the step that makes each new terminal window a session: what changes for a person
/// who opens a window. The run's list says it as one of its lines, and the step says it again as
/// a sentence when it has made the change. A session's output is kept up to seven days, and less
/// where the host's cap on retained output is reached first.
pub const TERMINALS_LINE: &str = "new terminal windows open as sessions; output is kept up to 7 days and your phone can open them";

/// [`TERMINALS_LINE`] as the sentence of the step that made the change.
pub const TERMINALS_DONE: &str = "New terminal windows open as sessions; output is kept up to 7 days and your phone can open them.";

/// The question when the person can use the short command.
pub const PROMPT: &str = "Press Enter to go on, or Ctrl-C to stop and run kr setup later.";

/// What setup says when the person stops at the opening, or when the opening cannot be answered. It
/// speaks of setup's own changes: what every command of this program does at its start is not
/// setup's.
pub const STOPPED: &str = "Setup changed nothing. Run kr setup when you are ready.";

/// The installer calls kr by its full path. Before Enter the profile cannot help,
/// and Ctrl-C ends the process before it can print a closing line.
fn question(host: &Host) -> (Shown, &'static str) {
    if !host.in_store || host.search_path.contains(&host.kr_directory) {
        return (Shown::said(PROMPT), STOPPED);
    }
    let relative = host.kr_directory.strip_prefix(&host.home).ok();
    let directory = relative.unwrap_or(&host.kr_directory);
    // Only show a command when the path is literal inside double quotes.
    let safe = directory.to_str().is_some_and(|path| {
        path.chars()
            .all(|c| c.is_alphanumeric() || " /._-+".contains(c))
    });
    let prompt = if safe {
        let program = Shown::within(directory, "kr");
        let prefix = if relative.is_some() { "$HOME/" } else { "" };
        shown!(
            "Press Enter to go on, or Ctrl-C to stop. To resume, run \"{}{}\" setup",
            prefix,
            program
        )
    } else {
        Shown::said(
            "Press Enter to go on, or Ctrl-C to stop. To resume, use the full path to kr followed by setup.",
        )
    };
    (prompt, "Setup changed nothing.")
}

/// The start line: what starts KalaReach, and when. Each of the three that the run does is in it.
fn start_line(now: bool, at_sign_in: bool, at_boot: bool) -> Option<&'static str> {
    match (now, at_sign_in, at_boot) {
        (true, true, true) => Some(
            "start KalaReach now, each time you sign in, and each time this computer starts (your user services then start at boot)",
        ),
        (true, false, true) => Some(
            "start KalaReach now, and each time this computer starts (your user services then start at boot)",
        ),
        (false, true, true) => Some(
            "start KalaReach each time you sign in, and each time this computer starts (your user services then start at boot)",
        ),
        (false, false, true) => Some(
            "start KalaReach each time this computer starts (your user services then start at boot)",
        ),
        (true, true, false) => Some("start KalaReach now, and each time you sign in"),
        (true, false, false) => Some("start KalaReach now"),
        (false, true, false) => Some("start KalaReach each time you sign in"),
        (false, false, false) => None,
    }
}

/// The last line: the sign-in and the pairing, whichever of the two the run takes. The pairing says
/// what a paired phone can do.
fn account_line(signs_in: bool, pairs: bool) -> Option<&'static str> {
    match (signs_in, pairs) {
        (true, true) => Some(
            "sign this computer in, then pair your phone (it can then control this computer's terminals)",
        ),
        (true, false) => Some("sign this computer in"),
        (false, true) => Some("pair your phone (it can then control this computer's terminals)"),
        (false, false) => None,
    }
}

/// What the course takes, one line for each change that the run can make, in the order of the
/// steps, each with its effect outside KalaReach. A skip takes its part out. The choice of how the
/// host starts is covered by the start line wherever the list has one (the run starts the host now,
/// at sign-in or at boot); the list names the choice by a line of its own only where it is taken
/// with no start line beside it.
fn lines(host: &Host, course: &Course) -> Vec<&'static str> {
    let takes = |step: Step| course.takes(step);
    let mut lines = Vec::new();
    // The line says only what the run does: the search path, the shell's entry, or both.
    match (takes(Step::Path), takes(Step::Shell)) {
        (true, true) => lines.push("put kr on your search path and into your shell"),
        (true, false) => lines.push("put kr on your search path"),
        (false, true) => lines.push("put kr into your shell"),
        (false, false) => {}
    }
    let start = start_line(
        takes(Step::Start),
        takes(Step::Login),
        takes(Step::Boot) && takes(Step::Linger),
    );
    if takes(Step::Startup) && start.is_none() {
        lines.push("let KalaReach start on its own (not as a system service)");
    }
    if takes(Step::Network) {
        lines.push("join the network, so that your phone can reach this computer");
    }
    lines.extend(start);
    if takes(Step::Power) {
        lines.push(if host.machine.battery {
            "keep this computer awake while an agent works (mains power only)"
        } else {
            "keep this computer awake while an agent works"
        });
    }
    if takes(Step::Terminals) {
        lines.push(TERMINALS_LINE);
    }
    if takes(Step::Agents) {
        lines.push(
            "connect Claude Code and Codex where they are installed (adds KalaReach's hooks to their settings)",
        );
    }
    lines.extend(account_line(takes(Step::Account), takes(Step::Pair)));
    lines
}

/// How the opening ended.
pub(super) enum Opened {
    /// The person stopped, or the opening could not be answered: setup has changed nothing.
    Stopped(&'static str),
    /// The run goes on. `told` is whether the notice of the daily read was shown above the prompt.
    Go { told: bool },
}

/// Says what this run can do, then the notice of the daily read where this build has one, and asks
/// once, so that the prompt is the last line. The run goes on where the person sent an empty line:
/// what was typed before the prompt is thrown away, and any other line shows the prompt again. The
/// end of the input and a read error are no answer: setup has changed nothing, and the run stops. A
/// run whose course takes no step changes nothing, asks nothing, and tells nothing here.
pub(super) fn opening(host: &Host, surface: &dyn Surface, course: &Course) -> Opened {
    let lines = lines(host, course);
    if lines.is_empty() {
        return Opened::Go { told: false };
    }
    surface.say(&Shown::said(HEADING));
    for line in lines {
        surface.say(&shown!("  - {}", line));
    }
    surface.say(&Shown::said(SKIPS));
    let told = tell_of_the_daily_read(host, surface);
    let (prompt, stopped) = question(host);
    loop {
        match surface.ask(&prompt) {
            Some(typed) if typed.is_empty() => return Opened::Go { told },
            Some(_) => {}
            None => return Opened::Stopped(stopped),
        }
    }
}
