//! The opening of a run in a terminal: the list of what this run will do, and the one question.
//!
//! The list reads what is already done through commands that only read, and changes nothing. A
//! line shows only where this system has that work and it is not done already, and the lines keep
//! the order in which the steps run. Where no host has started on this account, the reads that
//! would make its identity are not made: the work that they would find is taken as left to do.

use kr_client::shown;
use kr_client::shown::Shown;

use super::plan::{Plan, Record, Step};
use super::steps::{
    Agent, Host, Surface, agents_to_connect, pairing_has_work, path_has_work, shell_has_work,
    sign_in_has_work, tell_of_the_daily_read, turned_off,
};
use super::{login, start};

/// The line that heads the list.
const HEADING: &str = "KalaReach setup will:";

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

/// What this run will do, one line for each piece of work that is left, in the order of the steps.
fn lines(host: &Host, plan: &Plan, record: &Record, surface: &dyn Surface) -> Vec<&'static str> {
    // A step that an earlier run did and the person turned off has no line: the run leaves it off.
    let runs = |step: Step| !plan.skips(step) && !turned_off(host, record, step, surface);
    let mut lines = Vec::new();
    if (runs(Step::Path) && path_has_work(host)) || (runs(Step::Shell) && shell_has_work(surface)) {
        lines.push("put kr on your search path and into your shell");
    }
    let daemon = start::daemon_answers(host, surface);
    let now = runs(Step::Start) && !daemon;
    let at_sign_in = runs(Step::Login) && login::login_item_has_work(host, surface);
    // The host starts at boot only with both of its steps: the boot start itself, and lingering,
    // which lets the user services run before anyone signs in.
    let at_boot = runs(Step::Boot) && runs(Step::Linger) && login::boot_has_work(host, surface);
    lines.extend(start_line(now, at_sign_in, at_boot));
    if runs(Step::Power) && login::keep_awake_has_work(host, surface) {
        lines.push("keep this computer awake while an agent works (mains power only)");
    }
    if runs(Step::Agents) {
        lines.extend(agents_line(&agents_to_connect(host, surface)));
    }
    // The sign-in and the pairing are in the list only where the run does them: each step's own
    // conditions decide, and the account is read once, here, where the daemon answers. Nothing is
    // read of the devices where no daemon answers: a host that is not running has no list to read.
    let starting = runs(Step::Start);
    let signs_in = runs(Step::Account) && sign_in_has_work(host, surface, daemon, starting);
    let pairs = runs(Step::Pair) && pairing_has_work(host, surface, daemon, starting);
    lines.extend(account_line(signs_in, pairs));
    lines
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
/// run with nothing to do asks nothing, and tells nothing here.
pub(super) fn opening(host: &Host, plan: &Plan, record: &Record, surface: &dyn Surface) -> Opened {
    let lines = lines(host, plan, record, surface);
    if lines.is_empty() {
        return Opened::Go { told: false };
    }
    surface.say(&Shown::said(HEADING));
    for line in lines {
        surface.say(&shown!("  - {}", line));
    }
    let told = tell_of_the_daily_read(host, surface);
    loop {
        match surface.ask(&Shown::said(PROMPT)) {
            Some(typed) if typed.is_empty() => return Opened::Go { told },
            Some(_) => {}
            None => return Opened::Stopped,
        }
    }
}
