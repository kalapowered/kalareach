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
    Agent, Host, Surface, agents_to_connect, path_has_work, shell_has_work, turned_off,
};
use super::{login, start};

/// The line that heads the list.
const HEADING: &str = "KalaReach setup will:";

/// The question: the one that a run in a terminal asks.
const PROMPT: &str = "Press Enter to go on, or Ctrl-C to stop.";

/// What setup says when the person stops at the opening, or when the opening cannot be answered.
pub const STOPPED: &str = "Nothing was changed. Run kr setup when you are ready; kr setup --help names each step's own command.";

/// The start line: what starts KalaReach, and when. The boot start stands in place of the start at
/// sign-in where it applies.
fn start_line(now: bool, at_sign_in: bool, at_boot: bool) -> Option<&'static str> {
    match (now, at_boot, at_sign_in) {
        (true, true, _) => Some("start KalaReach now, and each time this computer starts"),
        (true, false, true) => Some("start KalaReach now, and each time you sign in"),
        (true, false, false) => Some("start KalaReach now"),
        (false, true, _) => Some("start KalaReach each time this computer starts"),
        (false, false, true) => Some("start KalaReach each time you sign in"),
        (false, false, false) => None,
    }
}

/// The agents line, naming only the agents that are left to connect.
fn agents_line(agents: &[Agent]) -> Option<&'static str> {
    match (
        agents.contains(&Agent::ClaudeCode),
        agents.contains(&Agent::Codex),
    ) {
        (true, true) => Some("connect Claude Code and Codex"),
        (true, false) => Some("connect Claude Code"),
        (false, true) => Some("connect Codex"),
        (false, false) => None,
    }
}

/// The last line: the sign-in and the pairing, whichever of the two the run takes.
fn account_line(plan: &Plan) -> Option<&'static str> {
    match (plan.skips(Step::Account), plan.skips(Step::Pair)) {
        (false, false) => Some("sign this computer in, then pair your phone"),
        (false, true) => Some("sign this computer in"),
        (true, false) => Some("pair your phone"),
        (true, true) => None,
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
    let now = runs(Step::Start) && !start::daemon_answers(host, surface);
    let at_sign_in = runs(Step::Login) && login::login_item_has_work(host, surface);
    let at_boot = (runs(Step::Boot) || runs(Step::Linger)) && login::boot_has_work(host, surface);
    lines.extend(start_line(now, at_sign_in, at_boot));
    if runs(Step::Power) && login::keep_awake_has_work(host, surface) {
        lines.push("keep this computer awake while an agent works (mains power only)");
    }
    if runs(Step::Agents) {
        lines.extend(agents_line(&agents_to_connect(host, surface)));
    }
    lines.extend(account_line(plan));
    lines
}

/// Says what this run will do and asks once. Gives true where the person sent an empty line: what
/// was typed before the prompt is thrown away, and any other line shows the prompt again. The end
/// of the input and a read error are no answer: nothing has been changed, and the run stops. A run
/// with nothing to do asks nothing.
pub(super) fn opening(host: &Host, plan: &Plan, record: &Record, surface: &dyn Surface) -> bool {
    let lines = lines(host, plan, record, surface);
    if lines.is_empty() {
        return true;
    }
    surface.say(&Shown::said(HEADING));
    for line in lines {
        surface.say(&shown!("  - {}", line));
    }
    loop {
        match surface.ask(&Shown::said(PROMPT)) {
            Some(typed) if typed.is_empty() => return true,
            Some(_) => {}
            None => return false,
        }
    }
}
