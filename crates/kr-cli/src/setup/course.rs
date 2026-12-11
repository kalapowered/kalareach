//! The course of one run: the steps that this run is allowed to take.
//!
//! The course is chosen from what the person said (`--skip` and `--yes`) and four facts of this
//! computer: the system, whether the person is in a desktop session, whether the computer has a
//! battery, and whether this process runs inside a KalaReach session. It runs no command and reads
//! no state, so nothing a step does can make it false. The opening prints a line for each step that
//! the course takes, and a step changes something only with the [`Go`] that the course gives it. A
//! step decides at its own time, from what it reads then, whether its work is done already.

use super::plan::{Plan, Step};
use super::steps::Host;

/// The right of a step to change something in this run. Only a [`Course`] makes one, and only for a
/// step that it took. The two calls that change something outside a command of this program (the
/// search path's write and the pairing's attach) take one, so that the types hold the law.
#[derive(Clone, Copy)]
pub struct Go(());

#[cfg(feature = "testing")]
impl Go {
    /// A right for the cases that drive the search path's writer alone, with no course. It exists
    /// under the `testing` feature only: a released program holds no way to make this right but the
    /// course's own.
    #[must_use]
    pub const fn for_the_writer_alone() -> Self {
        Self(())
    }
}

/// The steps that this run takes.
#[derive(Clone, Debug)]
pub struct Course {
    taken: Vec<Step>,
}

impl Course {
    /// Chooses the steps of the run from the person's options and the facts of `host`: those that
    /// the person did not skip, that the run answers yes to, and that apply on this system. A host
    /// that setup refuses has no course. Nothing is run and nothing is read.
    #[must_use]
    pub fn of(host: &Host, plan: &Plan) -> Self {
        if host.refusal().is_some() {
            return Self { taken: Vec::new() };
        }
        let wanted = |step: Step| !plan.skips(step) && plan.takes(step);
        // Only a run that asks signs in and pairs, and never inside a KalaReach session: `--yes`
        // and `--json` stop before both, and a session has no terminal outside itself.
        let asks = !plan.yes() && !host.in_session;
        // The host starts at boot only with both of its steps: the boot start itself, and
        // lingering, which lets the user services run before anyone signs in. Neither runs alone.
        let at_boot = !host.macos && wanted(Step::Boot) && wanted(Step::Linger);
        let taken = Step::ALL
            .into_iter()
            .filter(|step| match step {
                // The check reads and changes nothing, and is never taken.
                Step::Check => false,
                Step::Path
                | Step::Shell
                | Step::Startup
                | Step::Network
                | Step::Start
                | Step::Power
                | Step::Agents => wanted(*step),
                Step::Login => wanted(*step) && (host.macos || host.machine.desktop),
                Step::Boot | Step::Linger => at_boot,
                Step::Account | Step::Pair => asks && wanted(*step),
            })
            .collect();
        Self { taken }
    }

    /// Whether this run takes `step`: the opening has a line for it, and the step may change
    /// something.
    #[must_use]
    pub fn takes(&self, step: Step) -> bool {
        self.taken.contains(&step)
    }

    /// The right to change something in `step`, where the course took it.
    pub(super) fn go(&self, step: Step) -> Option<Go> {
        self.takes(step).then_some(Go(()))
    }
}
