//! The opening of a run in a terminal: the list of what this run will do, and the one question.
//!
//! The list prints the steps of the run's course, which read what is already done once, through
//! commands that only read, and changed nothing. A line shows only where this system has that work
//! and it is not done already, every step that changes something has one, and the lines keep the
//! order in which the steps run. Where no host has started on this account, the reads that would
//! make its identity are not made: the work that they would find is taken as left to do.

use kr_client::shown;
use kr_client::shown::Shown;

use super::course::Course;
use super::plan::Step;
use super::steps::{Agent, Host, Surface, tell_of_the_daily_read};

/// The line that heads the list.
const HEADING: &str = "KalaReach setup will:";

/// What the opening says where it could not read which devices are paired: this run starts no
/// pairing, whatever a later read would say.
const UNREAD_DEVICES: &str =
    "Setup could not read which devices are paired, so it starts no pairing.";

/// What the opening says where a daemon answers and it could not read this computer's account: this
/// run starts no sign-in, whatever a later read would say.
const UNREAD_ACCOUNT: &str =
    "Setup could not read this computer's account, so it starts no sign-in.";

/// The question: the one that a run in a terminal asks.
const PROMPT: &str = "Press Enter to go on, or Ctrl-C to stop.";

/// What setup says when the person stops at the opening, or when the opening cannot be answered.
pub const STOPPED: &str = "Nothing was changed. Run kr setup when you are ready; kr setup --help names each step's own command.";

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

/// The agents line, naming only the agents that are left to connect.
fn agents_line(agents: &[Agent]) -> Option<&'static str> {
    match (
        agents.contains(&Agent::ClaudeCode),
        agents.contains(&Agent::Codex),
    ) {
        (true, true) => {
            Some("connect Claude Code and Codex (adds KalaReach's hooks to their settings)")
        }
        (true, false) => Some("connect Claude Code (adds KalaReach's hooks to its settings)"),
        (false, true) => Some("connect Codex (adds KalaReach's hooks to its settings)"),
        (false, false) => None,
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

/// What the course takes, one line for each step that changes something, in the order of the steps.
/// The match over the steps names every step, so a step added to the run cannot be taken without a
/// line here: the run takes exactly the steps that this list names. The choice of how the host
/// starts is covered by the start line wherever the list has one (the run starts the host now, at
/// sign-in or at boot); the list names the choice by a line of its own only where it is taken with no
/// start line beside it.
fn lines(course: &Course) -> Vec<&'static str> {
    let mut said = Said::default();
    for step in Step::ALL.into_iter().filter(|step| course.takes(*step)) {
        match step {
            // The check reads and changes nothing, and is never taken.
            Step::Check => {}
            Step::Path => said.path = true,
            Step::Shell => said.shell = true,
            Step::Startup => said.startup = true,
            Step::Network => said.network = true,
            Step::Start => said.now = true,
            Step::Login => said.at_sign_in = true,
            // The host starts at boot only with both of its steps: the boot start itself, and
            // lingering, which lets the user services run before anyone signs in.
            Step::Boot | Step::Linger => said.at_boot = true,
            Step::Power => said.power = true,
            Step::Agents => said.agents = true,
            Step::Account => said.signs_in = true,
            Step::Pair => said.pairs = true,
        }
    }
    let start = start_line(said.now, said.at_sign_in, said.at_boot);
    let mut lines = Vec::new();
    // The line says only what the run does: the search path, the shell's entry, or both.
    match (said.path, said.shell) {
        (true, true) => lines.push("put kr on your search path and into your shell"),
        (true, false) => lines.push("put kr on your search path"),
        (false, true) => lines.push("put kr into your shell"),
        (false, false) => {}
    }
    if said.startup && start.is_none() {
        lines.push("let KalaReach start on its own (not as a system service)");
    }
    if said.network {
        lines.push("join the network, so that your phone can reach this computer");
    }
    lines.extend(start);
    if said.power {
        lines.push("keep this computer awake while an agent works (mains power only)");
    }
    if said.agents {
        lines.extend(agents_line(course.agents()));
    }
    lines.extend(account_line(said.signs_in, said.pairs));
    lines
}

/// Which of the lines of the opening the steps of the course call for.
#[derive(Default)]
struct Said {
    path: bool,
    shell: bool,
    startup: bool,
    network: bool,
    now: bool,
    at_sign_in: bool,
    at_boot: bool,
    power: bool,
    agents: bool,
    signs_in: bool,
    pairs: bool,
}

/// Says, in one line each, the reads of the course that failed where the failure hides a line.
fn say_the_reads_that_failed(surface: &dyn Surface, course: &Course) {
    if let Some(why) = course.account_unread() {
        why.show(surface);
        surface.say(&Shown::said(UNREAD_ACCOUNT));
    }
    if let Some(why) = course.devices_unread() {
        why.show(surface);
        surface.say(&Shown::said(UNREAD_DEVICES));
    }
}

/// How the opening ended.
pub(super) enum Opened {
    /// The person stopped, or the opening could not be answered: nothing has been changed.
    Stopped,
    /// The run goes on. `told` is whether the notice of the daily read was shown above the prompt.
    Go { told: bool },
}

/// Says what this run will do, then the notice of the daily read where this build has one, and asks
/// once, so that the prompt is the last line. The run goes on where the person sent an empty line:
/// what was typed before the prompt is thrown away, and any other line shows the prompt again. The
/// end of the input and a read error are no answer: nothing has been changed, and the run stops. A
/// run whose course takes no step changes nothing, asks nothing, and tells nothing here. A read that
/// failed and hides a line is said in one line, under the list: the account's state, which starts no
/// sign-in, and the list of devices, which starts no pairing; what the read wrote on its errors
/// comes before its line. A run with no list says them with no heading, and still asks nothing.
pub(super) fn opening(host: &Host, surface: &dyn Surface, course: &Course) -> Opened {
    let lines = lines(course);
    if lines.is_empty() {
        say_the_reads_that_failed(surface, course);
        return Opened::Go { told: false };
    }
    surface.say(&Shown::said(HEADING));
    for line in lines {
        surface.say(&shown!("  - {}", line));
    }
    say_the_reads_that_failed(surface, course);
    let told = tell_of_the_daily_read(host, surface);
    loop {
        match surface.ask(&Shown::said(PROMPT)) {
            Some(typed) if typed.is_empty() => return Opened::Go { told },
            Some(_) => {}
            None => return Opened::Stopped,
        }
    }
}
